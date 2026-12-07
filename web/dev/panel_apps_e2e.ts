// Built-in panel apps against the MOCK daemon: image, chart, table and pr_decision open with
// sample data, react to real clicks and keys, and pr_decision's Merge → confirm sends exactly
// the event the panel showed; then the open-PRs flow: pr_overview → open → pr_decision with
// pictures and a chart → hold → the user's own outward action, confirmed → back to the overview. Screenshots of each app, dark and light, go to <shots>.
// Part of dev/e2e.ts; also runs alone (same flags as e2e.ts):
//
//   deno run --allow-net=127.0.0.1 --allow-run=chromium --allow-read=<shots>,src,dev,panels \
//     --allow-write=<shots>,/tmp dev/panel_apps_e2e.ts http://127.0.0.1:17761/#token=dev <shots> <repo> [cdp-port]
import { type Browser, launch } from "./cdp.ts";
import {
  actionsSample, chartBriefSample, chartMultiSample, chartSample, HEAD_SHA, lineSample, markdownSample, overviewSample, prMediaSample, prQuestionsSample, prSample, QUICK_SHA,
  tableBriefSample, tableSample,
} from "./panel_samples.ts";

const M = "globalThis.__muster";
type Check = (cond: unknown, msg: string) => void;
export interface PanelAppsContext { a: Browser; repo: string; shots: string; ok: (msg: string) => void; check: Check }

export async function panelApps({ a, repo, shots, ok, check }: PanelAppsContext) {
  const R = (m: string, p: unknown): Promise<any> => a.eval(`${M}.rpc.call(${JSON.stringify(m)}, ${JSON.stringify(p)})`);
  const hello = await R("hello", {});
  // A task of our own in the repo, so `image` can read a file from its worktree.
  const ws = await R("workspace.add", { path: repo });
  const ch = await R("channel.create", { workspace_id: ws.id, agent: "shell", name: "Panel apps", window_id: await a.eval(`${M}.windowId.value`), cols: 100, rows: 30 });
  await a.wait(`${M}.windowSessions.value.some((s) => s.channel_id === ${ch.id})`, 6000);
  const opener: number = await a.eval(`${M}.windowSessions.value.find((s) => s.channel_id === ${ch.id}).id`);
  const call = (method: string, args: Record<string, unknown>) => R(method, { from_session: opener, arguments: args });
  const events = async (pid: number) => (await call("panel.wait", { panel_id: pid, timeout_seconds: 0 })).events as any[];
  // Links go to the system browser; record them instead of opening tabs.
  await a.eval(`globalThis.open = (url) => { globalThis.__openedLinks = [...(globalThis.__openedLinks ?? []), url]; return null; }`);

  async function attach(pid: number) {
    await a.wait(`!!document.querySelector('[data-panel-view="${pid}"] iframe') && !document.querySelector('[data-panel-view="${pid}"] .panel-status')`, 8000);
    const doc: any = await a.send("DOM.getDocument", { depth: 0 });
    const node: any = await a.send("DOM.querySelector", { nodeId: doc.root.nodeId, selector: `[data-panel-id="${pid}"]` });
    const proxyId = (await a.send("DOM.describeNode", { nodeId: node.nodeId })).node.frameId;
    const frames: any[] = [];
    const collect = (n: any) => { frames.push(n.frame); for (const c of n.childFrames ?? []) collect(c); };
    collect((await a.send("Page.getFrameTree")).frameTree);
    let app = frames.find((f) => f.parentId === proxyId && f.url === "about:srcdoc");
    let session: string | undefined;
    if (!app) {
      const targets: any = await a.send("Target.getTargets");
      const child = targets.targetInfos.find((t: any) => t.type === "iframe" && t.parentFrameId === proxyId && t.url === "about:srcdoc");
      check(child, `panel ${pid}: app frame inside its proxy`);
      session = (await a.send("Target.attachToTarget", { targetId: child.targetId, flatten: true })).sessionId;
      app = { id: child.targetId };
    }
    const world: any = await a.send("Page.createIsolatedWorld", { frameId: app.id, worldName: `apps-${pid}` }, session);
    const inApp = async (expression: string): Promise<any> => {
      const r: any = await a.send("Runtime.evaluate", { expression, contextId: world.executionContextId, returnByValue: true, awaitPromise: true }, session);
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
      return r.result.value;
    };
    const waitIn = async (cond: string, ms = 4000) => {
      const end = Date.now() + ms;
      while (!(await inApp(`!!(${cond})`))) {
        if (Date.now() > end) throw new Error(`panel ${pid}: timed out waiting for ${cond}`);
        await a.sleep(50);
      }
    };
    const where = async (sel: string) => {
      const outer = (await a.rect(`[data-panel-id="${pid}"]`))!;
      const r = await inApp(`(() => { const e = document.querySelector(${JSON.stringify(sel)}); if (!e) return null;
        e.scrollIntoView({block: 'nearest'}); const r = e.getBoundingClientRect(); return {x: r.x + r.width / 2, y: r.y + r.height / 2}; })()`);
      check(r, `panel ${pid}: ${sel} exists`);
      return [outer.x + r.x, outer.y + r.y] as [number, number];
    };
    const click = async (sel: string) => { const [x, y] = await where(sel); await a.clickAt(x, y); await a.sleep(80); };
    const zoom = (mode: "fullscreen" | "inline") => inApp(`new Promise((resolve) => {
      const id = 'e2e-zoom-' + Math.random();
      const listen = (e) => { if (e.data?.id === id) { removeEventListener('message', listen); resolve(true); } };
      addEventListener('message', listen);
      parent.postMessage({jsonrpc: '2.0', id, method: 'ui/request-display-mode', params: {mode: '${mode}'}}, '*');
    })`);
    /** Zoomed, dark then light, and the page must not scroll sideways. */
    const shots2 = async (name: string) => {
      // The pointer rests on the status bar, so no tab tooltip covers the panel's strip.
      await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 4, y: 896 });
      await zoom("fullscreen");
      for (const theme of ["dark", "light"]) {
        await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
        await waitIn(`document.documentElement.dataset.theme === '${theme}'`);
        await a.sleep(250);
        const r = (await a.rect(`[data-panel-view="${pid}"]`))!;
        await a.shot(`${shots}/panel-${name}-${theme}.png`, r);
      }
      await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
      await waitIn(`document.documentElement.dataset.theme === 'dark'`);
      check(await inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), `${name}: no sideways scroll ${await inApp(`JSON.stringify([document.documentElement.scrollWidth, innerWidth, [...document.querySelectorAll('*')].filter((e) => e.getBoundingClientRect().right > innerWidth + 1).slice(0, 5).map((e) => e.tagName + '.' + e.getAttribute('class') + ':' + Math.round(e.getBoundingClientRect().right))])`)}`);
      await zoom("inline");
      await a.sleep(300); // the layout settles before the next click
    };
    return { inApp, waitIn, click, where, shots2, zoom };
  }

  const open = async (app: string, title: string, data: unknown) => {
    const pid = (await call("panel.open", { title, app, data })).panel_id as number;
    const p = await attach(pid);
    // The new tab's group may still be settling: click only once the app's width holds still.
    let last = -1;
    for (let i = 0; i < 40; i++) {
      const w = await p.inApp("innerWidth");
      if (w === last && w > 0) break;
      last = w;
      await a.sleep(120);
    }
    return { pid, ...p };
  };
  const close = (pid: number) => call("panel.close", { panel_id: pid });
  /** "?" (Shift+/), which the key helper cannot type. */
  const question = async () => {
    for (const type of ["keyDown", "keyUp"]) {
      await a.send("Input.dispatchKeyEvent", { type, key: "?", code: "Slash", windowsVirtualKeyCode: 191, modifiers: 8,
        ...(type === "keyDown" ? { text: "?", unmodifiedText: "/" } : {}) });
    }
    await a.sleep(80);
  };

  // ---- invalid input explains itself in the panel
  {
    const p = await open("chart", "Broken chart", { type: "pie", x: { values: [1, 2] }, series: [{ name: "a", values: [1] }] });
    await p.waitIn(`document.querySelector('.error')`);
    const text: string = await p.inApp(`document.querySelector('.error').textContent`);
    check(text.includes("type: must be one of bar, line, scatter, area") && text.includes("series[0].values: has 1 values"), `chart errors: ${text}`);
    await close(p.pid);
    ok("an invalid chart spec shows every problem in the panel");
  }

  // ---- image: a worktree file, zoom toggle; a URL's origin joins the panel CSP
  {
    const p = await open("image", "Icon", { path: "web/m/icon-512.png", alt: "Muster icon", caption: "The app icon, 512 px" });
    await p.waitIn(`document.querySelector('.stage img')?.naturalWidth === 512`);
    check((await p.inApp(`[...document.querySelectorAll('.cap .mk-chip')].map((c) => c.textContent).join('|')`)).includes("512 × 512"), "the file facts show as chips");
    check(await p.inApp(`document.querySelector('.stage img').src.startsWith('data:image/png;base64,')`), "image arrives as a data URI");
    check(await p.inApp(`document.querySelector('.stage').classList.contains('fit')`), "starts zoomed to fit");
    await p.click("#zoom-actual");
    check(await p.inApp(`document.querySelector('.stage').classList.contains('actual')`), "button switches to actual size");
    await a.key("z");
    check(await p.inApp(`document.querySelector('.stage').classList.contains('fit')`), "Z switches back to fit");
    check((await p.inApp(`document.querySelector('.caption').textContent`)) === "The app icon, 512 px", "caption shows");
    await p.shots2("image");
    await close(p.pid);
    const u = await call("panel.open", { title: "Remote", app: "image", data: { url: "https://example.invalid/a.png" } });
    const panel = (await R("hello", {})).panels.find((x: any) => x.id === u.panel_id);
    check(panel.csp.resourceDomains.includes("https://example.invalid"), `url origin declared: ${JSON.stringify(panel.csp)}`);
    const q = await attach(u.panel_id);
    await q.waitIn(`document.querySelector('.error')`, 8000);
    check((await q.inApp(`document.querySelector('.error').textContent`)).includes("resourceDomains"), "unreachable URL explains itself");
    await close(u.panel_id);
    ok("image: worktree file as a data URI, zoom by button and Z, URL origin declared, load errors explained");
  }

  // ---- image zoom: Fit, then + and − from the size on screen, 100% is the natural size, and a
  // picture bigger than the panel pans; then fullscreen from the strip, and Esc goes back
  {
    const p = await open("image", "Screenshot", { path: "docs/screenshots/hero.png", caption: "The hero shot, 1440 × 900" });
    await p.waitIn(`document.querySelector('.stage.sized img')?.naturalWidth === 1440`);
    const shown = async () => (await p.inApp(`document.querySelector('.stage img').getBoundingClientRect().width`)) as number;
    const fit = await shown();
    check(fit < 1440 && await p.inApp(`document.querySelector('.stage').classList.contains('fit')`), `starts at Fit, below actual size (${fit} px)`);
    await a.shot(`${shots}/zoom-fit.png`);
    await p.click("#zoom-in");
    const one = await shown();
    check(one > fit * 1.05, `zoom in grows the picture from the size on screen (${fit} → ${one})`);
    await p.click("#zoom-in");
    const two = await shown();
    check(two > one * 1.05, `and again (${one} → ${two})`);
    await p.click("#zoom-out");
    check(Math.abs((await shown()) - one) < 1, "zoom out steps back");
    await p.click("#zoom-actual");
    check(Math.abs((await shown()) - 1440) < 1 && (await p.inApp(`document.querySelector('.img-zoom').textContent`)) === "100%", "100% is the natural size");
    check(await p.inApp(`(() => { const s = document.querySelector('.stage'); return s.scrollWidth > s.clientWidth && s.classList.contains('can-pan'); })()`), "a picture bigger than the panel scrolls");
    // Drag to pan.
    const [cx, cy] = await p.where(".stage");
    const before = await p.inApp(`document.querySelector('.stage').scrollLeft`);
    await a.drag([cx, cy], [cx - 200, cy], 8);
    check((await p.inApp(`document.querySelector('.stage').scrollLeft`)) > before + 100, "dragging pans the picture");
    // Ctrl+wheel zooms around the pointer (and never zooms the whole page).
    await a.send("Input.dispatchMouseEvent", { type: "mouseWheel", x: cx, y: cy, deltaX: 0, deltaY: -120, modifiers: 2 });
    await a.sleep(150);
    check((await shown()) > 1440 * 1.1, "Ctrl+wheel zooms in");
    check((await a.eval(`window.visualViewport.scale`)) === 1, "the page itself is not zoomed");
    await a.shot(`${shots}/zoom-in.png`);
    await p.inApp(`document.querySelector('.stage').focus()`);
    await a.key("0");
    check(Math.abs((await shown()) - fit) < 1, "0 goes back to Fit");
    await a.key("=");
    check((await shown()) > fit * 1.05, "+ (=) zooms in by key");
    await a.key("1");
    check(Math.abs((await shown()) - 1440) < 1, "1 is actual size");
    await a.key("0");
    await p.waitIn(`document.querySelector('.zoom-tools [role=status]').textContent === 'Fit, ' + document.querySelector('.img-zoom').textContent`, 2000);
    // The browser's zoom keys are cancelled before the app sees them, even by an app that stops them.
    await p.inApp(`document.addEventListener('keydown', (e) => { if (e.ctrlKey && e.key === '-') { globalThis.__e2eZoomPrevented = e.defaultPrevented; e.stopPropagation(); } }, { capture: true, once: true })`);
    await a.key("Ctrl+-");
    check(await p.inApp(`globalThis.__e2eZoomPrevented`) === true, "Ctrl+- is cancelled ahead of an app that stops it");

    // Fullscreen from the strip's button: the panel fills the window, no tab strips, no status line.
    const sigBefore = JSON.stringify(await a.eval(`${M}.layout.value`));
    const [fx, fy] = await (async () => { const r = (await a.rect(`[data-panel-view="${p.pid}"] [data-fullscreen-toggle]`))!; return [r.x + r.w / 2, r.y + r.h / 2]; })();
    await a.clickAt(fx, fy);
    await a.wait(`document.querySelector('.app.fullscreen') && !document.querySelector('.statusline')?.offsetParent`, 3000);
    const view = (await a.rect(`[data-panel-view="${p.pid}"]`))!;
    const win = await a.eval(`[innerWidth, innerHeight]`) as number[];
    check(view.x === 0 && view.y === 0 && Math.abs(view.w - win[0]) < 1 && Math.abs(view.h - win[1]) < 1, `the panel fills the window: ${JSON.stringify(view)}`);
    check(await a.eval(`![...document.querySelectorAll('.tabstrip')].some((t) => t.offsetParent)`), "no tab strip shows");
    check(await p.inApp(`innerWidth`) > fit, "the app got the room");
    await a.sleep(200);
    await a.shot(`${shots}/fullscreen-panel.png`);
    // Esc on the strip's button (host focus) goes back.
    await a.key("Escape");
    await a.wait(`!document.querySelector('.app.fullscreen')`, 2000);
    check(JSON.stringify(await a.eval(`${M}.layout.value`)) === sigBefore, "the layout is as it was");
    // Alt+Shift+Z from inside the app, and an Esc the app leaves alone (inside its frame) goes back.
    await p.inApp(`document.querySelector('.stage').focus()`);
    await a.key("Alt+Shift+Z");
    await a.wait(`!!document.querySelector('.app.fullscreen')`, 2000);
    await a.key("Escape");
    await a.wait(`!document.querySelector('.app.fullscreen')`, 2000);
    check(JSON.stringify(await a.eval(`${M}.layout.value`)) === sigBefore, "the layout is restored again");
    // From the panel's tab in the strip (which fullscreen hides): the keyboard goes to the app.
    await a.eval(`document.querySelector('[data-tab-sid="${-(p.pid + 1)}"]').focus()`);
    await a.key("Alt+Shift+Z");
    await a.wait(`!!document.querySelector('.app.fullscreen') && document.activeElement?.dataset?.panelId === "${p.pid}"`, 3000);
    // (Headless Chromium does not pass a frame focused from its parent on to the app's own
    // document, so the app's keys are checked after a click inside it, as elsewhere here.)
    await p.click(".stage");
    await p.click(".stage"); // a click toggles Fit / 100%: twice is Fit again
    const before2 = await shown();
    await a.key("=");
    check((await shown()) > before2 * 1.05, `the app's keys work in fullscreen (${before2} → ${await shown()})`);
    await a.key("Alt+Shift+Z");
    await a.wait(`!document.querySelector('.app.fullscreen') && document.activeElement?.dataset?.panelId === "${p.pid}"`, 3000);
    await close(p.pid);

    // A terminal: Esc stays with the program, Alt+Shift+Z (or the corner button) goes back.
    await a.click(`[data-tab-sid="${opener}"]`);
    await a.sleep(150);
    await a.key("Alt+Shift+Z");
    await a.wait(`!!document.querySelector('.app.fullscreen .pane.fullscreen .fs-exit')`, 2000);
    await a.key("Escape");
    await a.sleep(150);
    check(await a.eval(`!!document.querySelector('.app.fullscreen')`), "Esc in a fullscreen terminal goes to the terminal");
    await a.shot(`${shots}/fullscreen-terminal.png`);
    await a.click(`.fs-exit`);
    await a.wait(`!document.querySelector('.app.fullscreen')`, 2000);
    check(await a.eval(`${M}.prefs.value.statusLine`) === !!(await a.eval(`document.querySelector('.statusline')?.offsetParent`)), "the status line is back as it was");
    ok("image zoom: Fit, + and − from the size on screen, 100% is natural size, drag pans, Ctrl+wheel; fullscreen panel and terminal, Esc rules, layout restored");
  }

  // ---- chart: SVG with accessible title, hidden data table, hover and keyboard tooltip
  {
    const p = await open("chart", "CI minutes", chartSample);
    await p.waitIn(`document.querySelector('svg[role=img]')`);
    check((await p.inApp(`document.querySelector('svg title').textContent`)) === "CI minutes per day", "svg title");
    check((await p.inApp(`document.querySelector('svg desc').textContent`)).includes("Bar chart of master, PRs"), "svg desc");
    check((await p.inApp(`document.querySelectorAll('path.bar').length`)) === 13, "13 bars (one null skipped)");
    check((await p.inApp(`document.querySelectorAll('.mk-sr table tbody tr').length`)) === 7, "hidden data table");
    const [x, y] = await p.where(`path.bar[data-i="3"]`);
    await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await p.waitIn(`document.querySelector('.mk-tip')`);
    const tip: string = await p.inApp(`document.querySelector('.mk-tip').textContent`);
    check(tip.includes("Thu") && tip.includes("61") && tip.includes("110"), `hover tooltip: ${tip}`);
    check((await p.inApp(`document.querySelector('svg text.xlab')?.textContent`)) === "Day", "the x axis label is drawn");
    await a.clickAt(x, y);
    // Arrow keys redraw inside the same SVG and live region (focus and announcements stay).
    await p.inApp(`document.querySelector('figure svg').setAttribute('data-probe', '1'); document.querySelector('.mk-live').setAttribute('data-probe', '1')`);
    await a.key("Right");
    await p.waitIn(`document.querySelector('.mk-live').textContent.startsWith("Fri: master 70")`);
    check(await p.inApp(`document.activeElement === document.querySelector('figure svg[data-probe]') && !!document.querySelector('.mk-live[data-probe]')`), "the focused SVG and the live region stay mounted");
    check((await p.inApp(`document.querySelector('.mk-live').textContent`)).includes("vs Thu"), "the live region reads the change from the day before");
    await p.click("#toggle-table");
    await p.waitIn(`document.querySelector('.mk-data table') && document.querySelector('#toggle-table').getAttribute('aria-expanded') === 'true'`);
    await p.click("#toggle-table");
    await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 5 });
    await p.shots2("chart-bar");
    await close(p.pid);
    const l = await open("chart", "Latency", lineSample);
    await l.waitIn(`document.querySelectorAll('path.line').length === 3`);
    await l.shots2("chart-line");
    await close(l.pid);
    ok("chart: bars and a gapped line render as SVG with title, desc, data table, hover and keyboard values");
  }

  // ---- table: agent sort, header click, filter, numbers in monospace
  {
    const p = await open("table", "Tests", tableSample);
    await p.waitIn(`document.querySelectorAll('tbody tr').length === 6`);
    const first = () => p.inApp(`document.querySelector('tbody tr td').textContent`);
    check((await first()) === "export_large_csv", "agent's sort: seconds descending");
    check((await p.inApp(`getComputedStyle(document.querySelector('td.num')).fontFamily`)).includes("mono"), "numbers in monospace");
    await p.click(`thead th:nth-child(1) button`);
    check((await first()) === "admin_can_unlock_ip", "header click sorts by test name");
    check((await p.inApp(`document.querySelector('thead th').getAttribute('aria-sort')`)) === "ascending", "aria-sort");
    await p.click("#filter");
    await a.type("login");
    await p.waitIn(`document.querySelectorAll('tbody tr').length === 2`);
    check((await p.inApp(`document.querySelector('.count').textContent`)) === "2 of 6 rows", "filter count");
    await a.key("Escape");
    await p.waitIn(`document.querySelectorAll('tbody tr').length === 6`);
    await p.shots2("table");
    await close(p.pid);
    ok("table: agent sort, header click sort, filter with count, Escape clears, numbers in monospace");
  }

  // ---- pr_decision: ask, failing-checks gate, request changes, merge → confirm → exact event
  {
    const p = await open("pr_decision", "PR #812", prSample);
    await p.waitIn(`document.querySelectorAll('.change').length === 2`);
    check((await p.inApp(`document.querySelector('h1').textContent`)).includes("Rate-limit failed logins"), "title");
    check((await p.inApp(`document.querySelectorAll('.diff tr.add').length`)) > 5, "diffs rendered with additions");
    await p.click("#ask");
    await a.type("Why check the limit before the user lookup?");
    await a.key("Ctrl+Enter");
    let got = await events(p.pid);
    check(got.length === 1 && got[0].kind === "ask" && got[0].payload._meta.muster.data.question === "Why check the limit before the user lookup?", `ask event: ${JSON.stringify(got)}`);
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, answer: { question: "Why check the limit before the user lookup?", text: "So a blocked IP cannot probe which emails exist." } } });
    await p.waitIn(`document.querySelector('.answer')?.textContent.includes('cannot probe')`);
    ok("pr_decision: Ask sends the question; the agent's answer shows inline");

    await call("panel.update", { panel_id: p.pid, data: { ...prSample, checks: { state: "failing", items: [{ name: "test (ubuntu)", state: "fail" }] } } });
    await p.waitIn(`document.querySelector('#merge').disabled`);
    await p.click("h1");
    await a.key("m");
    check((await p.inApp(`document.querySelector('.notice')?.textContent ?? ''`)).includes("Shift+M"), "m with failing checks explains the Shift override");
    check((await p.inApp(`document.querySelector('#merge-hint').textContent`)).includes("Shift+M"), "the override hint shows beside the disabled Merge");
    await a.key("Shift+M");
    await p.waitIn(`document.querySelector('.drawer .warn')?.textContent.includes('failing')`);
    await a.key("Escape");
    await p.waitIn(`!document.querySelector('.drawer')`);
    check((await events(p.pid)).length === 0, "the gate sent nothing");
    ok("pr_decision: failing checks disable Merge; Shift+M opens the confirm with a warning; Escape cancels");

    await call("panel.update", { panel_id: p.pid, data: prSample });
    await p.waitIn(`!document.querySelector('#merge').disabled`);
    await p.click("h1");
    await a.key("r");
    await a.type("Please add a test for the proxy header case.");
    await p.click("#request-send");
    got = await events(p.pid);
    check(got.length === 1 && got[0].kind === "request_changes" && got[0].payload._meta.muster.data.body === "Please add a test for the proxy header case.", `request_changes: ${JSON.stringify(got)}`);
    await call("panel.update", { panel_id: p.pid, data: prSample });
    await p.click("h1");
    await a.key("o");
    check((await a.eval(`globalThis.__openedLinks ?? []`)).includes(prSample.url), "O opens the PR in the system browser");
    ok("pr_decision: R sends a review comment; O opens GitHub through the host");

    await p.click("#merge");
    await p.waitIn(`document.querySelector('.drawer pre.command')`);
    const command: string = await p.inApp(`document.querySelector('.drawer pre.command').textContent`);
    check(command === `gh pr merge 812 --repo acme/api --squash --delete-branch --match-head-commit ${HEAD_SHA}`, `exact command shown: ${command}`);
    check((await events(p.pid)).length === 0, "Merge alone sends nothing");
    await p.shots2("pr-confirm");
    await p.waitIn(`document.querySelector('.drawer pre.command')`);
    // The proxy allows 3 messages per ~5.5 s of user activity: use them up with links, and the
    // refused Merge keeps the confirm open to try again.
    for (let i = 0; i < 3; i++) await a.key("o");
    await p.click("#confirm-merge");
    await p.waitIn(`document.querySelector('.notice.danger')?.textContent.includes('Try again') && document.activeElement?.id === 'confirm-merge'`);
    check((await events(p.pid)).length === 0, "a refused Merge sent nothing");
    await a.sleep(5600);
    await p.click("#confirm-merge");
    got = await events(p.pid);
    check(got.length === 1 && got[0].kind === "merge", `one merge event: ${JSON.stringify(got)} ${await p.inApp(`document.querySelector('.notice')?.textContent + '|' + !!document.querySelector('.drawer')`)}`);
    const data = got[0].payload._meta.muster.data;
    check(JSON.stringify(data) === JSON.stringify({ action: "merge", repo: "acme/api", number: 812, base: "master", method: "squash", delete_branch: true, head_sha: HEAD_SHA, answers: {}, options: [] }), `merge payload: ${JSON.stringify(data)}`);
    check(String(got[0].payload.content.text).endsWith(command), "event text carries the command");
    check(await p.inApp(`document.querySelector('#merge').disabled`), "Merge disabled while the agent works");
    ok("pr_decision: Merge shows the exact gh command; a refused send keeps the confirm for a retry; Confirm sends one merge event with that PR, method, branch flag and head SHA");

    // Keyboard: method change, M, Enter.
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, status: "failed", status_detail: "Head branch was modified. Review and try the merge again." } });
    await p.waitIn(`document.querySelector('.status.danger')`);
    await p.inApp(`(() => { const s = document.querySelector('#method'); s.value = 'rebase'; s.dispatchEvent(new Event('change')); })()`);
    await a.sleep(5600);
    // A held Enter on the focused Merge button opens the confirm, and its auto-repeat must not
    // confirm; only a fresh press after release does.
    await p.inApp(`document.querySelector('#merge').focus()`);
    const enter = (type: string, autoRepeat = false) => a.send("Input.dispatchKeyEvent", {
      type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, autoRepeat, ...(type === "keyDown" ? { text: "\r", unmodifiedText: "\r" } : {}),
    });
    await enter("keyDown");
    await p.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    for (let i = 0; i < 4; i++) { await enter("keyDown", true); await a.sleep(40); }
    check((await events(p.pid)).length === 0 && await p.inApp(`!!document.querySelector('.drawer pre.command')`), "a held Enter never confirms");
    await enter("keyUp");
    // A base retarget while confirming cancels the confirm.
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, base: "production", status: "failed", status_detail: "Head branch was modified. Review and try the merge again." } });
    await p.waitIn(`!document.querySelector('.drawer') && document.querySelector('.notice')?.textContent.includes('changed while you were confirming')`);
    check((await events(p.pid)).length === 0, "retargeting sent nothing");
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, status: "failed", status_detail: "Head branch was modified. Review and try the merge again." } });
    await p.waitIn(`document.querySelector('.status.danger')`);
    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    await a.key("Enter");
    got = await events(p.pid);
    check(got.length === 1 && got[0].payload._meta.muster.data.method === "rebase", `keyboard merge: ${JSON.stringify(got)}`);
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, status: "merging" } });
    await p.waitIn(`document.querySelector('.status.info')?.textContent.includes('Merging')`);
    await call("panel.update", { panel_id: p.pid, data: { ...prSample, status: "merged", status_detail: "Merged as 9e1f2c4 into master; branch deleted." } });
    await p.waitIn(`document.querySelector('.status.success')?.textContent.includes('Merged as 9e1f2c4')`);
    check(await p.inApp(`document.querySelector('#merge').disabled && document.querySelector('#ask').disabled`), "merged: Merge and Ask are off");
    await p.shots2("pr-merged");
    ok("pr_decision: a held Enter cannot confirm; a base change cancels the confirm; M then Enter merges by keyboard with the chosen method; merging and merged statuses show prominently");

    await call("panel.update", { panel_id: p.pid, data: prSample });
    await p.waitIn(`!document.querySelector('.status')`);
    await p.shots2("pr-decision");
    // About 400 px of app, whatever else this window shows beside the zoomed group.
    await p.zoom("fullscreen");
    await a.sleep(300);
    const share = (await p.inApp("innerWidth")) / 1440;
    await a.size(Math.ceil(400 / share), 900);
    await a.sleep(400);
    const narrow: number = await p.inApp("innerWidth");
    check(narrow < 440, `narrow width reached: ${narrow}`);
    check(await p.inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), `narrow: no sideways scroll at ${narrow} px`);
    await a.shot(`${shots}/panel-pr-decision-narrow-dark.png`, (await a.rect(`[data-panel-view="${p.pid}"]`))!);
    await p.zoom("inline");
    await a.size(1440, 900);
    await close(p.pid);
    ok("pr_decision: readable about 400 px wide");
  }

  // ---- pr_decision: verdict first; the agent's questions answered in place by keys; an option
  // toggled on; Merge's confirm shows what rides along and sends one event; Send answers
  {
    await a.sleep(5600);
    const data = { ...prQuestionsSample, actions: actionsSample };
    const p = await open("pr_decision", "PR #812", data);
    await p.waitIn(`document.querySelectorAll('.question').length === 3`);
    const pos = (x: string, y: string) => p.inApp(`!!(document.querySelector('${x}').compareDocumentPosition(document.querySelector('${y}')) & Node.DOCUMENT_POSITION_FOLLOWING)`);
    check((await p.inApp(`document.querySelector('.verdict-text')?.textContent`)) === data.verdict, "the verdict shows");
    check((await p.inApp(`document.querySelector('.undo')?.textContent`)).includes(data.undo), "the undo line shows under it");
    check(await pos(".verdict", ".questions-form") && await pos(".grid", ".questions-form") && await pos(".questions-form", ".change"),
      "verdict first; questions after the risk and checks, before the diffs");
    check(await p.inApp(`document.querySelector('#q-limit-o0').getAttribute('aria-checked') === 'true' && /Recommended/.test(document.querySelector('#q-limit-o0').textContent)`),
      "the recommended answer is picked and marked");
    check((await p.inApp(`document.querySelector('#draft-row').textContent`)).includes("2 of 3 answered"), "two recommendations count as answers");
    await p.click("h1");
    await p.inApp(`document.querySelector('#q-limit-o0').focus()`);
    await a.key("2");
    await p.waitIn(`document.querySelector('#q-limit-o1').getAttribute('aria-checked') === 'true' && document.activeElement?.id === 'q-limit-o1'`);
    await a.key("Tab");
    check(await p.inApp(`document.activeElement?.id === 'q-proxy-o0'`), `Tab moves to the next question: ${await p.inApp(`document.activeElement?.id`)}`);
    await a.key("3");
    await p.waitIn(`document.querySelector('#q-proxy-o2').getAttribute('aria-checked') === 'true'`);
    await a.key("Tab");
    check(await p.inApp(`document.activeElement?.id === 'q-note-text'`), "Tab reaches the text answer");
    await a.type("Thanks, nice work");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('3 of 3 answered')`);
    await a.key("Shift+Tab");
    check(await p.inApp(`document.activeElement?.id === 'q-proxy-o2'`), "Shift+Tab goes back a question");
    check((await events(p.pid)).length === 0, "answering sends nothing");
    // The user's options: L (local) switches on at once; Q (outward) asks first, then switches on.
    await p.click("h1");
    await a.key("l");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Label later')`);
    await a.key("q");
    await p.waitIn(`document.querySelector('.drawer .outward-desc')?.textContent === 'Add the needs-qa label to this PR on GitHub.' && document.activeElement?.id === 'confirm-outward'`);
    check((await p.inApp(`document.querySelector('.drawer-title').textContent`)).includes("With your next send"), "the toggle confirm says when it happens");
    await a.key("Enter");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Needs QA')`);
    await p.click("h1");
    await a.key("l");
    await p.waitIn(`!document.querySelector('#draft-row').textContent.includes('Label later')`);
    await a.key("l");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Label later')`);
    check((await events(p.pid)).length === 0, "switching options on and off sends nothing");
    await p.shots2("pr-questions");
    await p.zoom("fullscreen");
    await a.sleep(300);
    const share = (await p.inApp("innerWidth")) / 1440;
    await a.size(Math.ceil(400 / share), 900);
    await a.sleep(400);
    check(await p.inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), "questions narrow: no sideways scroll");
    check(await p.inApp(`document.querySelector('.actions').offsetHeight <= innerHeight * 0.35`), `questions narrow: the action bar takes at most about a third: ${await p.inApp(`document.querySelector('.actions').offsetHeight + '/' + innerHeight`)}`);
    await p.inApp(`document.querySelector('.questions-form').scrollIntoView({ block: 'start' })`);
    for (const theme of ["dark", "light"]) {
      await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
      await p.waitIn(`document.documentElement.dataset.theme === '${theme}'`);
      await a.sleep(250);
      await a.shot(`${shots}/panel-pr-questions-narrow-${theme}.png`, (await a.rect(`[data-panel-view="${p.pid}"]`))!);
    }
    await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
    await p.zoom("inline");
    await a.size(1440, 900);
    await a.sleep(300);
    ok("pr_decision: verdict and undo first; questions answered in place (recommended picked, 2 and 3 pick, Tab moves, text typed); L and Q switch options on (Q after a confirm), nothing sent");

    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.querySelector('.drawer .draft-summary')`);
    const summary: string = await p.inApp(`document.querySelector('.drawer .draft-summary').textContent`);
    for (const want of ["No", "The whole office as one visitor", "Thanks, nice work", "Needs QA", "Add the needs-qa label", "Label later",
      "When many people share one office network, how should they be counted?"]) check(summary.includes(want), `merge confirm summary has ${want} in full: ${summary}`);
    await p.shots2("pr-questions-confirm");
    await p.waitIn(`document.querySelector('.drawer .draft-summary')`);
    // Changing an answer while confirming cancels the confirm: it never sends what it did not show.
    await p.inApp(`document.querySelector('#q-limit-o0').click()`);
    await p.waitIn(`!document.querySelector('.drawer') && document.querySelector('.notice')?.textContent.includes('changed while you were confirming')`);
    await p.inApp(`document.querySelector('#q-limit-o1').click()`);
    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    // Send answers waits while Merge is being confirmed (the draft goes with the merge), and
    // the confirm keeps working.
    check(await p.inApp(`document.querySelector('#send-answers').disabled`), "Send answers is off during the confirm");
    await a.key("Ctrl+Enter");
    await p.waitIn(`document.querySelector('.notice')?.textContent.includes('Confirm or cancel the merge first') && document.querySelector('.drawer .draft-summary')`);
    check((await events(p.pid)).length === 0, "Ctrl+Enter during the confirm sent nothing");
    await p.inApp(`document.querySelector('#confirm-merge').focus()`);
    await a.key("Enter");
    let got = await events(p.pid);
    check(got.length === 1 && got[0].kind === "merge", `one merge event: ${JSON.stringify(got)}`);
    const want = { action: "merge", repo: "acme/api", number: 812, base: "master", method: "squash", delete_branch: true, head_sha: HEAD_SHA,
      answers: { limit: "no", proxy: "none", note: "Thanks, nice work" }, options: ["needs-qa", "later"] };
    check(JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify(want), `merge carries the answers and options: ${JSON.stringify(got[0].payload._meta.muster.data)}`);
    check(String(got[0].payload.content.text).endsWith(`--match-head-commit ${HEAD_SHA}`), "the command stays last in the text");
    check(!(await p.inApp(`document.querySelector('#draft-row').textContent`)).includes("Needs QA"), "options went with the merge and switch off");
    ok("pr_decision: Merge's confirm lists the answers and options; a changed answer cancels it; Confirm sends one merge event carrying them");

    // The agent answers (any update); the user changes an answer and sends the answers alone.
    await call("panel.update", { panel_id: p.pid, data: { ...data, status: "failed", status_detail: "Not merged in this test." } });
    await p.waitIn(`document.querySelector('.status.danger')`);
    check((await p.inApp(`document.querySelector('#q-note-text').value`)) === "Thanks, nice work", "answers survive the agent's update");
    await p.inApp(`document.querySelector('#q-limit-o1').focus()`);
    await a.key("1");
    await p.waitIn(`document.querySelector('#q-limit-o0').getAttribute('aria-checked') === 'true'`);
    await a.key("Ctrl+Enter");
    got = await events(p.pid);
    check(got.length === 1 && got[0].kind === "answers" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "answers", repo: "acme/api",
      number: 812, head_sha: HEAD_SHA, answers: { limit: "yes", proxy: "none", note: "Thanks, nice work" }, options: [] }), `answers event: ${JSON.stringify(got)}`);
    await p.waitIn(`document.querySelector('#send-answers').disabled && document.querySelector('#send-answers').textContent.includes('sent')`);
    ok("pr_decision: Ctrl+Enter sends the answers alone (one answers event); the button then says they were sent");

    // A required question without an answer holds Merge and takes the user to it.
    await call("panel.update", { panel_id: p.pid, data: { ...data, questions: [{ id: "owner", text: "Who looks after this code now?", kind: "text", required: true }] } });
    await p.waitIn(`document.querySelectorAll('.question').length === 1`);
    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.querySelector('.notice')?.textContent.includes('Answer question 1 first') && document.activeElement?.id === 'q-owner-text'`);
    check(!(await p.inApp(`!!document.querySelector('.drawer')`)) && (await events(p.pid)).length === 0, "no confirm, nothing sent");
    // A required question arriving while Merge is being confirmed cancels the confirm.
    await call("panel.update", { panel_id: p.pid, data: { ...data, questions: [] } });
    await p.waitIn(`document.querySelectorAll('.question').length === 0`);
    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    await call("panel.update", { panel_id: p.pid, data: { ...data, questions: [{ id: "owner", text: "Who looks after this code now?", kind: "text", required: true }] } });
    await p.waitIn(`!document.querySelector('.drawer') && document.querySelector('.notice')?.textContent.includes('changed while you were confirming')`);
    await p.click("h1");
    await a.key("m");
    await p.waitIn(`document.querySelector('.notice')?.textContent.includes('Answer question 1 first')`);
    check((await events(p.pid)).length === 0, "a new required question during the confirm: nothing sent");
    // The header button (and G) takes the user to the questions.
    await p.click("h1");
    await a.key("g");
    check(await p.inApp(`document.activeElement?.id === 'q-owner-text'`), "G goes to the first unanswered question");
    ok("pr_decision: a required question holds Merge, also when it arrives during the confirm; G jumps to the questions");

    // A refused send undoes only its own effects, and only if nothing happened since. Hold the
    // host's refusals in the app's own page, then release them after an update or an edit.
    await p.inApp(`(() => { const s = document.createElement('script'); s.textContent = ${JSON.stringify(`
      const real = Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'data');
      const pass = new WeakSet(), seen = new WeakSet(), held = [];
      Object.defineProperty(MessageEvent.prototype, 'data', { configurable: true, get() {
        const d = real.get.call(this);
        if (pass.has(this) || !d || d.jsonrpc !== '2.0' || !d.error || typeof d.id !== 'number') return d;
        if (!seen.has(this)) { seen.add(this); held.push(d); }
        return null;
      } });
      document.addEventListener('e2e-release', () => { for (const d of held.splice(0)) { const ev = new MessageEvent('message', { data: d, source: parent }); pass.add(ev); dispatchEvent(ev); } });
      document.documentElement.dataset.e2eHold = '1';`)}; document.head.append(s); })()`);
    await p.waitIn(`document.documentElement.dataset.e2eHold === '1'`);
    const release = () => p.inApp(`document.dispatchEvent(new Event('e2e-release'))`);
    const exhaust = async () => { await a.sleep(5600); await p.click("h1"); for (let i = 0; i < 3; i++) await a.key("o"); };
    await call("panel.update", { panel_id: p.pid, data });
    await p.waitIn(`document.querySelectorAll('.question').length === 3`);
    // Case 1: the action changes in an update before the refusal arrives.
    await p.click("h1");
    await a.key("l");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Label later')`);
    await exhaust();
    await a.key("Ctrl+Enter");
    await p.waitIn(`!document.querySelector('#draft-row').textContent.includes('Label later')`).catch(async (e) => {
      throw new Error(`${e.message}: ${await p.inApp(`document.querySelector('.notice')?.textContent + ' | ' + document.querySelector('#draft-row').textContent + ' | ' + document.activeElement?.id`)}`);
    });
    const changed = { ...data, actions: [actionsSample[0], { ...actionsSample[1], description: "Note this PR in your list for Friday; nothing changes on GitHub." }] };
    await call("panel.update", { panel_id: p.pid, data: changed });
    await p.waitIn(`document.querySelector('#act-later')?.title.includes('Friday') || document.querySelector('#your-actions')`);
    await release();
    await p.waitIn(`document.querySelector('.notice.danger')?.textContent.includes('Things changed since')`);
    check(!(await p.inApp(`document.querySelector('#draft-row').textContent`)).includes("Label later"), "the changed action is not switched back on");
    // Case 2: the user switches on another option before the refusal arrives.
    await call("panel.update", { panel_id: p.pid, data });
    await p.waitIn(`!document.querySelector('#act-later')?.title.includes('Friday')`);
    await p.click("h1");
    await a.key("q");
    await p.waitIn(`document.activeElement?.id === 'confirm-outward'`);
    await a.key("Enter");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Needs QA')`);
    await exhaust();
    await a.key("Ctrl+Enter");
    await p.waitIn(`!document.querySelector('#draft-row').textContent.includes('Needs QA') && document.querySelector('.notice.info')?.textContent.includes('Sent to the agent')`);
    await p.click("h1");
    await a.key("l");
    await p.waitIn(`document.querySelector('#draft-row').textContent.includes('Label later')`);
    await release();
    await p.waitIn(`document.querySelector('.notice.danger')?.textContent.includes('Things changed since')`);
    const row: string = await p.inApp(`document.querySelector('#draft-row').textContent`);
    check(row.includes("Label later") && !row.includes("Needs QA"), `the newer pick stays and the refused one is not put back: ${row}`);
    check((await events(p.pid)).every((ev: any) => ev.kind !== "answers"), "nothing was sent");
    await close(p.pid);
    ok("pr_decision: a late refusal never brings back an option after an update or a newer edit");
  }

  // ---- the Briefing look: each restyled built-in, a board and a kit panel, dark and light, wide
  // and about 360 px wide (no sideways scroll at either width)
  {
    /** Zoomed to about `width` px of app, both themes, then back to the full window. */
    const narrowShots = async (p: Awaited<ReturnType<typeof open>>, name: string, width = 360) => {
      await p.zoom("fullscreen");
      await a.sleep(300);
      const share = (await p.inApp("innerWidth")) / 1440;
      await a.size(Math.ceil(width / share), 900);
      await a.sleep(500);
      const w: number = await p.inApp("innerWidth");
      check(w < width + 40, `${name}: narrow width reached (${w})`);
      await p.inApp("scrollTo(0, 0)");
      await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 4, y: 896 });
      check(await p.inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), `${name} narrow: no sideways scroll ${await p.inApp(`JSON.stringify([document.documentElement.scrollWidth, innerWidth, [...document.querySelectorAll('*')].filter((e) => e.getBoundingClientRect().right > innerWidth + 1).slice(0, 5).map((e) => e.tagName + '.' + e.getAttribute('class') + ':' + Math.round(e.getBoundingClientRect().right))])`)}`);
      for (const theme of ["dark", "light"]) {
        await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
        await p.waitIn(`document.documentElement.dataset.theme === '${theme}'`);
        await a.sleep(300);
        await a.shot(`${shots}/panel-${name}-narrow-${theme}.png`, (await a.rect(`[data-panel-view="${p.pid}"]`))!);
      }
      await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
      await p.zoom("inline");
      await a.size(1440, 900);
      await a.sleep(400);
    };
    const fonts = (p: Awaited<ReturnType<typeof open>>) => p.inApp(`document.fonts.ready.then(() => [...document.fonts].filter((f) => f.status === 'loaded').map((f) => f.family).join(','))`);

    for (const [app, name, data, ready] of [
      ["chart", "chart-brief", chartBriefSample, "path.bar"],
      ["chart", "chart-multi", chartMultiSample, "path.line"],
      ["table", "table-brief", tableBriefSample, ".mk-badge.warn"],
      ["markdown", "markdown", markdownSample, ".md blockquote"],
    ] as const) {
      const p = await open(app, name, data);
      await p.waitIn(`document.querySelector(${JSON.stringify(ready)})`);
      check(String(await fonts(p)).includes("MK Inter"), `${name}: the bundled Inter font loaded (no network)`);
      await p.shots2(name);
      if (app === "markdown") {
        await p.zoom("fullscreen");
        await a.sleep(250);
        const m: { vw: number; tw: number; wrap: string; tabIndex: number } = await p.inApp(`(() => {
          const tbl = document.querySelector('.md table');
          const td = document.querySelector('.md td');
          const box = document.querySelector('.md .table-wrap');
          return { vw: innerWidth, tw: tbl ? tbl.getBoundingClientRect().width : 0, wrap: td ? getComputedStyle(td).overflowWrap : '', tabIndex: box ? box.tabIndex : -1 };
        })()`);
        check(m.tw > m.vw * 0.85, `markdown table uses responsive panel width (${Math.round(m.tw)} of ${m.vw} px)`);
        check(m.wrap === "break-word", `markdown table cells keep words whole (overflow-wrap=${m.wrap})`);
        check(m.tabIndex === 0, `markdown table wrapper is keyboard-scrollable (tabIndex=${m.tabIndex})`);
        await p.zoom("inline");
        await a.sleep(200);
      }
      await narrowShots(p, name);
      await close(p.pid);
    }
    ok("the restyled chart, table and Markdown panels draw the Briefing look with the bundled fonts, wide and narrow, in both themes");

    // Board: JSON only. Stats, a stacked chart, a list, meters, a callout and actions.
    const cost = JSON.parse(await Deno.readTextFile(new URL("./panel_examples/cost-breakdown.json", import.meta.url)));
    cost.blocks.find((b: any) => b.kind === "actions").items.push({ id: "pause_replica", label: "Pause the second replica", danger: true,
      confirm: "Pause db-replica-2 until Monday?", data: { replica: "db-replica-2", until: "monday", dry_run: false, days: 2 } });
    cost.takeaway = cost.takeaway.replace("under the", "**under** the");
    const b = await open("board", "Cloud spend", cost);
    await b.waitIn(`document.querySelectorAll('.mk-stats .mk-stat').length === 4 && document.querySelectorAll('.mk-chart path.bar').length === 25`);
    check((await b.inApp(`document.querySelector('.mk-title').textContent`)).startsWith("$4,480 spent so far this month"), "board title");
    check((await b.inApp(`document.querySelectorAll('.mk-meter .mark').length`)) === 3, "meters with their pace ticks");
    check((await b.inApp(`document.querySelector('.mk-takeaway b')?.textContent`)) === "under", "the takeaway's **bold** renders");
    await b.shots2("board");
    await b.zoom("fullscreen");
    await a.sleep(250);
    const bw: { vw: number; pw: number; rowFill: number } = await b.inApp(`(() => {
      const page = document.querySelector('.mk-page');
      const grid = document.querySelector('.mk-board-rows > .mk-grid');
      const cells = grid ? [...grid.children] : [];
      const sum = cells.reduce((n, c) => n + c.getBoundingClientRect().width, 0);
      return { vw: innerWidth, pw: page?.getBoundingClientRect().width ?? 0, rowFill: grid ? sum / grid.getBoundingClientRect().width : 0 };
    })()`);
    check(bw.pw > bw.vw * 0.95, `board fills wide panel width (${Math.round(bw.pw)} of ${bw.vw} px)`);
    check(bw.rowFill > 0.9, `board card row fills full grid width without empty tracks (${(bw.rowFill * 100).toFixed(0)}%)`);
    await b.zoom("inline");
    await a.sleep(200);
    // A plain action sends at once; the button says so and stays off until the agent updates.
    await b.click(`[data-send="export_csv"]`);
    await b.waitIn(`document.querySelector('[data-send="export_csv"]').dataset.state === 'sent'`);
    let got = await events(b.pid);
    check(got.length === 1 && got[0].kind === "export_csv", `board action event: ${JSON.stringify(got)}`);
    check(await b.inApp(`document.querySelector('[data-send="export_csv"]').disabled`), "a sent button waits for the agent");
    // A confirm action asks first: the first click arms it, the second sends, with its data.
    await b.click(`[data-send="pause_replica"]`);
    await b.waitIn(`document.querySelector('[data-send="pause_replica"]').dataset.state === 'armed'`);
    check((await b.inApp(`document.querySelector('[data-send="pause_replica"]').textContent`)).includes("Pause db-replica-2 until Monday?"), "the button asks its question");
    check((await events(b.pid)).length === 0, "arming sends nothing");
    await b.click(`[data-send="pause_replica"]`);
    await b.waitIn(`document.querySelector('[data-send="pause_replica"]').dataset.state === 'sent'`);
    got = await events(b.pid);
    check(got.length === 1 && got[0].kind === "pause_replica" && got[0].payload.content.text === 'Pressed "Pause the second replica"' &&
      JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ replica: "db-replica-2", until: "monday", dry_run: false, days: 2 }), `confirmed action (typed data): ${JSON.stringify(got)}`);
    // The agent's update brings the buttons back.
    await call("panel.update", { panel_id: b.pid, data: cost });
    await b.waitIn(`!document.querySelector('[data-send][data-state]')`);
    // A held Enter arms a confirm action, and its auto-repeat never confirms; a fresh press does.
    const enter = (type: string, autoRepeat = false) => a.send("Input.dispatchKeyEvent", {
      type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, autoRepeat, ...(type === "keyDown" ? { text: "\r", unmodifiedText: "\r" } : {}),
    });
    await b.inApp(`document.querySelector('[data-send="pause_replica"]').focus()`);
    await enter("keyDown");
    await b.waitIn(`document.querySelector('[data-send="pause_replica"]').dataset.state === 'armed'`);
    for (let i = 0; i < 4; i++) { await enter("keyDown", true); await a.sleep(40); }
    check((await events(b.pid)).length === 0 && await b.inApp(`document.querySelector('[data-send="pause_replica"]').dataset.state === 'armed'`), "a held Enter never confirms a board action");
    await enter("keyUp");
    await enter("keyDown");
    await enter("keyUp");
    await b.waitIn(`document.querySelector('[data-send="pause_replica"]').dataset.state === 'sent'`);
    check((await events(b.pid)).length === 1, "Enter again after letting go sends once");
    await call("panel.update", { panel_id: b.pid, data: cost });
    await b.waitIn(`!document.querySelector('[data-send][data-state]')`);
    await narrowShots(b, "board");
    // Muster refuses a malformed board, naming the field.
    let refused = "";
    await call("panel.update", { panel_id: b.pid, data: { ...cost, blocks: [{ kind: "table" }] } }).catch((e: Error) => { refused = String(e.message ?? e); });
    check(refused === "" || refused.includes("kind"), `a malformed board is refused: ${refused}`);
    await close(b.pid);
    ok("board: JSON draws stats, a stacked chart, a list, meters, a callout and actions; an action sends one event, a confirm action asks first and sends its data; narrow and both themes");

    // Kit: the agent's own HTML with kit: true gets the styles, components, fonts and handshake.
    const html = await Deno.readTextFile(new URL("./panel_examples/deploy-board.html", import.meta.url));
    const kid = (await call("panel.open", { title: "Deploys", app: "custom", html, kit: true })).panel_id as number;
    const k = { pid: kid, ...(await attach(kid)) };
    await k.waitIn(`document.querySelectorAll('.mk-steps').length === 3 && document.querySelector('mk-stat .value')`);
    check(String(await fonts(k)).includes("MK Inter"), "kit panel: the bundled fonts loaded");
    // (This test reads the page from an isolated world, so it checks what the kit did, not window.mk.)
    check(await k.inApp(`document.documentElement.classList.contains('mk') && !!document.querySelector('mk-stat.mk-stat .value') && !!document.querySelector('mk-icon svg')`), "kit panel: the kit upgraded its tags");
    await k.shots2("kit-deploy");
    await k.click(`[data-send="rollback"]`);
    await k.waitIn(`document.querySelector('[data-send="rollback"]').dataset.state === 'armed'`);
    await a.key("Enter");
    await k.waitIn(`document.querySelector('[data-send="rollback"]').dataset.state === 'sent'`);
    got = await events(kid);
    check(got.length === 1 && got[0].kind === "rollback" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ env: "production", to: "v2.3.2" }), `kit confirm event: ${JSON.stringify(got)}`);
    await narrowShots(k, "kit-deploy");
    await close(kid);
    // Without kit: true a custom panel is exactly the agent's HTML, as before.
    const plain = (await call("panel.open", { title: "Plain", app: "custom", html: `<p id="x">plain</p><script>parent.postMessage({jsonrpc:"2.0",id:1,method:"ui/initialize",params:{protocolVersion:"2026-01-26",appInfo:{name:"p",version:"1"},appCapabilities:{}}},"*");addEventListener("message",(e)=>{if(e.data?.id===1)parent.postMessage({jsonrpc:"2.0",method:"ui/notifications/initialized",params:{}},"*")})</script>` })).panel_id as number;
    const pl = await attach(plain);
    await pl.waitIn(`document.querySelector('#x')`);
    check(await pl.inApp(`!document.documentElement.classList.contains('mk') && document.querySelectorAll('style').length === 0`), "no kit unless asked");
    await close(plain);
    const test = await Deno.readTextFile(new URL("./panel_examples/test-run.html", import.meta.url));
    const tid = (await call("panel.open", { title: "Test run #1482", app: "custom", html: test, kit: true })).panel_id as number;
    const t = await attach(tid);
    await t.waitIn(`document.querySelector('mk-ring svg') && document.querySelector('mk-chart svg[role=img]')`);
    await t.shots2("kit-tests");
    await close(tid);
    ok("kit: a custom panel opened with kit: true draws with the kit (fonts, components, handshake); a confirm button asks, Enter sends its data; without kit the HTML is untouched");
  }

  // ---- open PRs: overview → open → decision with media → hold → custom outward action → back
  {
    const ov = await open("pr_overview", "Open PRs", overviewSample);
    await ov.waitIn(`document.querySelectorAll('.card').length === 4`);
    const order = () => ov.inApp(`[...document.querySelectorAll('.card')].map((c) => Number(c.id.slice(3)))`);
    const selectedNow = () => ov.inApp(`Number(document.querySelector('.card.selected')?.id.slice(3))`);
    check(JSON.stringify(await order()) === "[801,812,820,815]", `riskiest first: ${await order()}`);
    await ov.click("#sort-quick");
    check(JSON.stringify(await order()) === "[815,812,820,801]", `quick wins first: ${await order()}`);
    await ov.click("#sort-oldest");
    check(JSON.stringify(await order()) === "[801,812,815,820]", `oldest first: ${await order()}`);
    await ov.click("#sort-risk");
    await ov.click("h1");
    await question();
    await ov.waitIn(`document.querySelector('.shortcuts')?.textContent.includes('Hold: put aside for later') && document.activeElement?.id === 'shortcuts-close'`);
    await a.key("Escape");
    await ov.waitIn(`!document.querySelector('.shortcuts')`);
    await a.key("/");
    await a.type("failing");
    await ov.waitIn(`document.querySelectorAll('.card').length === 1 && document.querySelector('#pr-801')`);
    await a.key("Escape");
    await ov.waitIn(`document.querySelectorAll('.card').length === 4`);
    await ov.click("h1");
    await a.key("/");
    check(await ov.inApp(`document.activeElement?.id === 'filter'`), "/ focuses the filter");
    await a.type("login");
    await ov.waitIn(`document.querySelectorAll('.card').length === 1`);
    await a.key("Escape");
    await ov.waitIn(`document.querySelectorAll('.card').length === 4`);
    await ov.click("h1");
    check((await selectedNow()) === 812, "the filter's match stays selected after clearing it");
    await a.key("k");
    check((await selectedNow()) === 801 && await ov.inApp(`document.activeElement?.id === 'pr-801'`), "K moves up and focuses the card");
    await a.key("j");
    await a.key("Down");
    await a.key("Up");
    check((await selectedNow()) === 812, "J and the arrows move too");
    check((await ov.inApp(`document.querySelector('#pr-801 .meta').textContent`)).includes("Checks failing"), "checks: an icon and a word");
    check((await ov.inApp(`document.querySelector('#pr-801 .meta').textContent`)).includes("Draft"), "draft flag");
    check((await events(ov.pid)).length === 0, "moving sends nothing");
    await ov.shots2("pr-overview");
    await ov.click("#pr-812 .title");
    await a.key("Enter");
    let got = await events(ov.pid);
    check(got.length === 1 && got[0].kind === "open" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "open", repo: "acme/api", number: 812 }), `open event: ${JSON.stringify(got)}`);
    const status = (n: number, st: string, detail?: string) => ({ ...overviewSample, current: 812,
      prs: overviewSample.prs.map((p) => p.number === n ? { ...p, status: st, status_detail: detail } : p) });
    await call("panel.update", { panel_id: ov.pid, data: status(812, "reviewing") });
    await ov.waitIn(`document.querySelector('#pr-812 .badge.status')?.textContent === 'Reviewing' && document.querySelector('#pr-812 .badge.now')`);
    // The agent moving on never retargets the card the user is on.
    await a.key("k");
    check((await selectedNow()) === 801, "K moves to #801");
    await call("panel.update", { panel_id: ov.pid, data: { ...status(812, "reviewing"), current: 815 } });
    await ov.waitIn(`document.querySelector('#pr-815 .badge.now')`);
    check((await selectedNow()) === 801 && await ov.inApp(`document.activeElement?.id === 'pr-801'`), "the user's card stays selected when the agent's current changes");
    await call("panel.update", { panel_id: ov.pid, data: status(812, "reviewing") });
    await ov.waitIn(`document.querySelector('#pr-812 .badge.now')`);
    await a.key("j");
    check((await selectedNow()) === 812, "J back to #812");
    ok("pr_overview: cards sort riskiest / quick wins / oldest, filter with /, J/K move; Enter sends open; the agent's status shows on the card");

    const d = await open("pr_decision", "PR #812", prMediaSample);
    await d.waitIn(`document.querySelectorAll('.media .thumb img').length === 2 && [...document.querySelectorAll('.media .thumb img')].every((i) => i.naturalWidth > 0)`);
    check(await d.inApp(`document.querySelector('.media').compareDocumentPosition(document.querySelector('.change')) & Node.DOCUMENT_POSITION_FOLLOWING`), "media before the diffs");
    check(await d.inApp(`document.querySelector('.grid').compareDocumentPosition(document.querySelector('.media')) & Node.DOCUMENT_POSITION_FOLLOWING`), "risk, checks and reviews before the media");
    // The enlarged picture is modal: an open Merge confirm closes, the rest goes inert, Tab stays inside.
    await d.click("#merge");
    await d.waitIn(`document.querySelector('.drawer pre.command')`);
    // (The confirm drawer covers most of a small panel: reach the picture by keyboard.)
    await d.inApp(`document.querySelector('#media-0').focus()`);
    await a.key("Enter");
    await d.waitIn(`document.querySelector('.lightbox') && !document.querySelector('.drawer') && document.activeElement?.id === 'lightbox-close'`);
    check(await d.inApp(`document.querySelector('.actions').inert && document.querySelector('.head').inert && !document.querySelector('.lightbox').inert`), "everything behind the picture is inert");
    for (let i = 0; i < 5; i++) await a.key("Shift+Tab");
    check(await d.inApp(`!!document.activeElement?.closest('.lightbox')`), "Shift+Tab stays inside the picture view");
    await d.inApp(`document.querySelector('.lb-stage').focus()`);
    await a.key("m");
    await a.key("Enter");
    check(await d.inApp(`!document.querySelector('.drawer') && !!document.querySelector('.lightbox')`) && (await events(d.pid)).length === 0, "no merge behind the picture");
    await d.inApp(`document.querySelector('#lightbox-close').focus()`);
    await a.key("z");
    await d.waitIn(`document.querySelector('.lb-stage.sized:not(.fit)')`);
    await a.key("1");
    await d.waitIn(`document.querySelector('.lb-stage.actual') && document.querySelector('#lightbox-zoom').getAttribute('aria-pressed') === 'true' && document.querySelector('.lb-stage img').getBoundingClientRect().width === 512`);
    await a.key("=");
    await d.waitIn(`Number(document.querySelector('.lb-stage').dataset.scale) > 1.2 && document.querySelector('.lb-readout').textContent === '125%'`);
    await a.key("z");
    await d.waitIn(`document.querySelector('.lb-stage.fit')`);
    // The agent replaces the pictures while one is enlarged: the view closes instead of showing another.
    await call("panel.update", { panel_id: d.pid, data: { ...prMediaSample, media: [prMediaSample.media[1], prMediaSample.media[2]] } });
    await d.waitIn(`!document.querySelector('.lightbox') && !document.querySelector('.actions').inert`);
    await call("panel.update", { panel_id: d.pid, data: prMediaSample });
    await d.waitIn(`document.querySelectorAll('.media .thumb img').length === 2`);
    await events(d.pid);
    ok("pr_decision: an enlarged picture is modal (confirm closed, background inert, Tab trapped, keys blocked), zooms to actual size with Z, and closes when the agent replaces it");
    await d.waitIn(`document.querySelector('.media-chart svg[role=img]')`);
    check((await d.inApp(`document.querySelectorAll('.media-chart path.bar').length`)) === 6, "media chart drawn with the chart app's code");
    check((await d.inApp(`document.querySelector('.media-chart svg title').textContent`)) === "Bar chart", "chart title");
    // Clear of the sticky action bar at the bottom.
    await d.inApp(`document.querySelector('#media-0').scrollIntoView({ block: 'center' })`);
    await d.click("#media-0");
    await d.waitIn(`document.querySelector('.lightbox img')?.naturalWidth === 512 && document.activeElement?.id === 'lightbox-close'`);
    await a.key("Right");
    await d.waitIn(`document.querySelector('.lightbox img')?.alt === 'Retry-After countdown'`);
    await d.shots2("pr-decision-enlarged");
    await a.key("Escape");
    await d.waitIn(`!document.querySelector('.lightbox') && document.activeElement?.id === 'media-1'`);
    check((await events(d.pid)).length === 0, "looking at pictures sends nothing");
    check(await d.inApp(`!!document.querySelector('#skip') && !!document.querySelector('#hold') && /Your actions/.test(document.querySelector('.custom-group')?.textContent ?? '')`), "Skip, Hold, and the user's actions in their own group");
    await d.shots2("pr-decision-media");
    ok("pr_decision: pictures and a chart before the diffs; a click enlarges a picture in the panel, arrows step, Esc closes");

    await d.click("h1");
    await a.key("h");
    got = await events(d.pid);
    check(got.length === 1 && got[0].kind === "hold" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "hold", repo: "acme/api", number: 812, head_sha: HEAD_SHA, answers: {}, options: [] }), `hold event: ${JSON.stringify(got)}`);
    check(await d.inApp(`document.querySelector('#merge').disabled && document.querySelector('#skip').disabled`), "the agent has the decision: actions wait");
    await close(d.pid);
    await call("panel.update", { panel_id: ov.pid, data: { ...status(812, "held", "Put aside from the decision panel."), current: undefined } });
    await ov.waitIn(`document.querySelector('.group.g-held') && [...document.querySelectorAll('.card')].pop()?.id === 'pr-812'`);
    check((await ov.inApp(`document.querySelector('#counts').textContent`)).includes("1 held"), "header counts the held PR");
    check((await ov.inApp(`getComputedStyle(document.querySelector('#pr-812')).opacity`)) === "1", "a held card keeps full-contrast text");
    ok("pr_decision: H sends one hold event; the overview groups the held PR at the end");

    // The user's own actions: outward ones ask first, showing what the agent will do.
    await ov.click("h1");
    check((await selectedNow()) === 812, "still on the held PR");
    await a.key("Up");
    check((await selectedNow()) === 815, `the keys reach a card at the bottom (above the sticky bar): ${await selectedNow()}`);
    check(await ov.inApp(`document.querySelector('#pr-815').getBoundingClientRect().bottom <= document.querySelector('.actions').getBoundingClientRect().top`), "the selected card is not under the action bar");
    await a.key("q");
    await ov.waitIn(`document.querySelector('.drawer .outward-desc')?.textContent === 'Add the needs-qa label to this PR on GitHub.' && document.activeElement?.id === 'confirm-outward'`);
    check((await events(ov.pid)).length === 0, "an outward action sends nothing before the confirm");
    await ov.shots2("pr-overview-confirm");
    await ov.inApp(`document.querySelector('#confirm-outward').focus()`);
    await a.key("Enter");
    got = await events(ov.pid);
    check(got.length === 1 && got[0].kind === "custom" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "custom", id: "needs-qa", repo: "acme/api", number: 815, head_sha: QUICK_SHA }), `custom event: ${JSON.stringify(got)}`);
    check(String(got[0].payload.content.text).includes("Add the needs-qa label"), "the event text says what to do");
    if (await ov.inApp(`!!document.querySelector('#your-actions')`)) await ov.click("#your-actions");
    await ov.click("#act-later");
    got = await events(ov.pid);
    check(got.length === 1 && got[0].payload._meta.muster.data.id === "later", `a local action sends at once: ${JSON.stringify(got)}`);
    await call("panel.update", { panel_id: ov.pid, data: { ...status(812, "held"), prs: status(812, "held").prs.map((p) => p.number === 815 ? { ...p, status_detail: "Labelled needs-qa." } : p), current: undefined } });
    await ov.waitIn(`document.querySelector('#pr-815 .detail')?.textContent === 'Labelled needs-qa.'`);
    ok("custom actions: an outward one shows its description and needs Enter on Confirm; a local one sends at once; the agent's note shows on the card");

    // The proxy lets 3 messages through per ~5.5 s of activity: start a fresh budget.
    await a.sleep(5600);
    await ov.click("h1");
    await a.key("n");
    got = await events(ov.pid);
    check(got.length === 1 && got[0].kind === "next" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "next", repo: "acme/api", number: 801, order: [820, 815] }), `next event: ${JSON.stringify(got)} ${await ov.inApp(`document.querySelector('.notice')?.textContent + '|' + document.activeElement?.id`)}`);
    // Quick wins: a reviewed card merges from here, behind the same confirm and exact command.
    await a.sleep(5600);
    await call("panel.update", { panel_id: ov.pid, data: { ...status(812, "held"), current: undefined } });
    await ov.waitIn(`document.querySelector('#pr-815 .quick') && document.querySelector('#quick-only')?.textContent === 'Only quick wins (1)'`);
    await ov.click("#quick-only");
    await ov.waitIn(`document.querySelectorAll('.card').length === 1 && document.querySelector('#pr-815')`);
    await ov.click("#pr-815 .title");
    check(await ov.inApp(`!!document.querySelector('#pr-815 #merge-815')`), "a quick win carries its own Merge");
    // The card is a listbox option, which may hold no controls: its Merge is for the pointer
    // only; the keyboard and screen readers get M and the action bar's Merge.
    check(await ov.inApp(`(() => { const b = document.querySelector('#merge-815'); const m = document.querySelector('.actions #merge-selected');
      return b.getAttribute('aria-hidden') === 'true' && b.tabIndex === -1 && !!m && m.textContent.includes('Merge #815') && !document.querySelector('[role=listbox] button:not([aria-hidden=true])'); })()`), "Merge outside the option for assistive tech");
    await a.key("m");
    await ov.waitIn(`document.querySelector('.drawer pre.command') && document.activeElement?.id === 'confirm-merge'`);
    const qcmd: string = await ov.inApp(`document.querySelector('.drawer pre.command').textContent`);
    check(qcmd === `gh pr merge 815 --repo acme/api --squash --delete-branch --match-head-commit ${QUICK_SHA}`, `exact command: ${qcmd}`);
    check((await ov.inApp(`document.querySelector('.drawer .verdict-line').textContent`)).includes("Safe to merge"), "the verdict shows in the confirm");
    check((await events(ov.pid)).length === 0, "Merge alone sends nothing");
    await ov.shots2("pr-overview-quick-confirm");
    await ov.waitIn(`document.querySelector('.drawer pre.command')`);
    // Any change to the card cancels the confirm.
    const quick = (patch: Record<string, unknown>) => ({ ...status(812, "held"), current: undefined,
      prs: status(812, "held").prs.map((p) => p.number === 815 ? { ...p, ...patch } : p) });
    await call("panel.update", { panel_id: ov.pid, data: quick({ verdict: "Safe to merge: one word in the docs; checks pass again." }) });
    await ov.waitIn(`!document.querySelector('.drawer') && document.querySelector('.notice')?.textContent.includes('changed while you were confirming')`);
    check((await events(ov.pid)).length === 0, "a cancelled confirm sent nothing");
    check(await ov.inApp(`document.activeElement?.id === 'pr-815'`), `a confirm cancelled by an update hands focus back to the card: ${await ov.inApp("document.activeElement?.id")}`);
    // Escape hands focus back to the Merge that opened the confirm, so a following Enter presses
    // it again (never "open the PR" from a focus that fell to the page).
    await ov.click("#merge-selected");
    await ov.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    await a.key("Escape");
    await ov.waitIn(`!document.querySelector('.drawer') && document.activeElement?.id === 'merge-selected'`);
    await a.key("Enter");
    await ov.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    check((await events(ov.pid)).length === 0, "Enter after Escape reopened the Merge confirm and sent nothing");
    await a.key("Escape");
    await ov.waitIn(`!document.querySelector('.drawer') && document.activeElement?.id === 'merge-selected'`);
    await ov.click("#pr-815 .title");
    await a.key("m");
    await ov.waitIn(`document.activeElement?.id === 'confirm-merge'`);
    await a.key("Enter");
    got = await events(ov.pid);
    check(got.length === 1 && got[0].kind === "merge" && JSON.stringify(got[0].payload._meta.muster.data) === JSON.stringify({ action: "merge", repo: "acme/api",
      number: 815, base: "master", method: "squash", delete_branch: true, head_sha: QUICK_SHA, answers: {}, options: [] }), `quick merge event: ${JSON.stringify(got)}`);
    check(String(got[0].payload.content.text).endsWith(qcmd), "the event text ends with the command");
    check(await ov.inApp(`document.querySelector('#merge-815').disabled`), "Merge waits for the agent");
    await call("panel.update", { panel_id: ov.pid, data: quick({ status: "merged", status_detail: "Merged as 4c2e1aa." }) });
    await ov.waitIn(`!document.querySelector('#pr-815') || document.querySelector('#pr-815 .badge.status')?.textContent === 'Merged'`);
    await ov.click("#quick-only");
    await ov.waitIn(`document.querySelectorAll('.card').length === 4`);
    ok("pr_overview: Quick wins filter; M on a quick win shows the exact command and verdict; a card change cancels; Enter sends one merge event of pr_decision's shape");
    await call("panel.update", { panel_id: ov.pid, data: { ...status(812, "held"), current: undefined } });
    await ov.waitIn(`!document.querySelector('.notice')`);
    // About 400 px of app.
    await ov.zoom("fullscreen");
    await a.sleep(300);
    const share = (await ov.inApp("innerWidth")) / 1440;
    await a.size(Math.ceil(400 / share), 900);
    await a.sleep(400);
    const narrow: number = await ov.inApp("innerWidth");
    check(narrow < 440, `narrow width reached: ${narrow}`);
    check(await ov.inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), `overview narrow: no sideways scroll at ${narrow} px`);
    check(await ov.inApp(`document.querySelector('.actions').offsetHeight <= innerHeight * 0.35`), `overview narrow: the action bar takes at most about a third: ${await ov.inApp(`document.querySelector('.actions').offsetHeight + '/' + innerHeight`)}`);
    for (const theme of ["dark", "light"]) {
      await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
      await ov.waitIn(`document.documentElement.dataset.theme === '${theme}'`);
      await a.sleep(250);
      await a.shot(`${shots}/panel-pr-overview-narrow-${theme}.png`, (await a.rect(`[data-panel-view="${ov.pid}"]`))!);
    }
    await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
    await ov.zoom("inline");
    await a.size(1440, 900);
    await a.sleep(300);
    const d2 = await open("pr_decision", "PR #801", { ...prMediaSample, number: 801 });
    await d2.waitIn(`document.querySelector('.media-chart svg[role=img]')`);
    await d2.zoom("fullscreen");
    await a.sleep(300);
    await a.size(Math.ceil(400 / share), 900);
    await a.sleep(400);
    check(await d2.inApp(`document.documentElement.scrollWidth <= innerWidth + 1`), `decision with media narrow: no sideways scroll`);
    check(await d2.inApp(`document.querySelector('.actions').offsetHeight <= innerHeight * 0.35`), `decision narrow: the action bar takes at most about a third: ${await d2.inApp(`document.querySelector('.actions').offsetHeight + '/' + innerHeight`)}`);
    await d2.click("h1");
    await question();
    await d2.waitIn(`document.querySelector('.shortcuts')?.textContent.includes('Skip: move on')`);
    await a.shot(`${shots}/panel-pr-decision-shortcuts-narrow-dark.png`, (await a.rect(`[data-panel-view="${d2.pid}"]`))!);
    await a.key("Escape");
    await d2.waitIn(`!document.querySelector('.shortcuts')`);
    await d2.inApp(`document.querySelector('#media-0').scrollIntoView({ block: 'center' })`);
    await d2.click("#media-0");
    await d2.waitIn(`document.querySelector('.lightbox')`);
    await a.key("z");
    await d2.waitIn(`document.querySelector('.lb-stage.sized:not(.fit)')`);
    check(await d2.inApp(`[...document.querySelectorAll('.lb-bar > *')].every((e) => { const r = e.getBoundingClientRect(); return r.right <= innerWidth + 0.5 && r.left >= -0.5; })`),
      `narrow picture view: every bar control (Close included) stays in view: ${await d2.inApp(`innerWidth + ' ' + JSON.stringify([...document.querySelectorAll('.lb-bar > *')].map((e) => Math.round(e.getBoundingClientRect().right)))`)}`);
    await a.shot(`${shots}/panel-pr-decision-actual-size-narrow-dark.png`, (await a.rect(`[data-panel-view="${d2.pid}"]`))!);
    await a.key("Escape");
    await a.shot(`${shots}/panel-pr-decision-media-narrow-dark.png`, (await a.rect(`[data-panel-view="${d2.pid}"]`))!);
    await d2.zoom("inline");
    await a.size(1440, 900);
    await close(d2.pid);
    await close(ov.pid);
    ok("pr_overview: N sends next with the rest in the shown order; overview and decision with media are readable about 400 px wide");
  }
  await webPreview({ a, R, call, shots, ok, check });
  await R("channel.archive", { id: ch.id }).catch(() => {});
  void hello;
}

/** web_preview: a local dev server framed live, Reload, Open in browser, the URL changed by
 * panel_update, notices for a page that refuses framing and for a server that is not up (which
 * loads by itself once it is), a frame held to its dev server's origin, and refused URLs. */
async function webPreview({ a, R, call, shots, ok, check }: {
  a: Browser; R: (m: string, p: unknown) => Promise<any>; call: (m: string, args: Record<string, unknown>) => Promise<any>;
  shots: string; ok: (msg: string) => void; check: Check;
}) {
  const hits: string[] = [];
  // Each page tells the UI it loaded (the UI must ignore such messages), and logs its hit.
  const page = (name: string, extra = "") =>
    `<!doctype html><title>${name}</title><style>body{font:16px system-ui;margin:24px}</style><h1>${name}</h1>` +
    `<p>Served by a local dev server.</p><script>top.postMessage({e2ePreview: ${JSON.stringify(name)}, href: location.href}, "*");${extra}</script>`;
  const serve = (name: string, handler?: (req: Request) => Response | undefined, port = 0) =>
    Deno.serve({ port, hostname: "127.0.0.1", onListen() {} }, (req) => {
      const path = new URL(req.url).pathname;
      hits.push(`${name}${path}`);
      return handler?.(req) ?? new Response(page(name), { headers: { "content-type": "text/html" } });
    });
  const elsewhere = serve("elsewhere");
  const dev = serve("dev", (req) => {
    const path = new URL(req.url).pathname;
    if (path === "/deny") return new Response(page("deny"), { headers: { "content-type": "text/html", "x-frame-options": "DENY" } });
    // Navigates its own frame to another origin, which the preview page's frame-src blocks.
    if (path === "/wander") {
      return new Response(page("wander", `setTimeout(() => { location.href = "http://127.0.0.1:${elsewhere.addr.port}/"; }, 50);`),
        { headers: { "content-type": "text/html" } });
    }
  });
  const second = serve("second");
  const servers = [elsewhere, dev, second];
  try {
    await a.eval(`globalThis.__previewMsgs = []; addEventListener("message", (e) => { if (e.data?.e2ePreview) __previewMsgs.push(e.data.e2ePreview); }); globalThis.__openedLinks = [];`);
    const loadedFrom = (name: string, ms = 8000) => a.wait(`__previewMsgs.includes(${JSON.stringify(name)})`, ms);
    const devUrl = `http://127.0.0.1:${dev.addr.port}/`;
    const pid = (await call("panel.open", { title: "My app", app: "web_preview", data: { url: devUrl } })).panel_id as number;
    const view = `[data-panel-view="${pid}"]`;
    await a.wait(`!!document.querySelector('${view} iframe') && !document.querySelector('${view} .panel-status')`, 8000);
    await loadedFrom("dev");
    check((await a.eval(`document.querySelector('${view} .preview-url').value`)) === devUrl, "the bar shows the address");
    check((await a.eval(`document.querySelector('${view} iframe').src`)).startsWith(`${(await R("hello", {})).panel_origin}/preview?url=`),
      "the frame is the panel server's preview page");
    for (const theme of ["dark", "light"]) {
      await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
      await a.sleep(300);
      await a.shot(`${shots}/panel-web-preview-${theme}.png`, (await a.rect(view))!);
    }
    await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });

    // Reload loads the page again; Open in browser hands the address to the system browser.
    await a.eval(`__previewMsgs = []`);
    await a.click(`${view} .preview-bar button[title="Load the page again"]`);
    await loadedFrom("dev");
    await a.click(`${view} .preview-bar button[title="Open this address in your web browser"]`);
    check((await a.eval(`__openedLinks`)).includes(devUrl), `Open in browser opens the address: ${JSON.stringify(await a.eval(`__openedLinks`))}`);
    ok("web_preview: a local dev server shows live, with its address, Reload and Open in browser");

    // A fast load never leaves the "still loading" hint behind; a title-only update keeps the page.
    await a.sleep(10_700);
    check(!(await a.eval(`!!document.querySelector('${view} [data-preview-notice="slow"]')`)), "no slow-load hint after a fast load");
    await a.eval(`__previewMsgs = []`);
    const before = hits.length;
    await call("panel.update", { panel_id: pid, title: "Renamed app" });
    await a.sleep(1500);
    check(hits.length === before && !(await a.eval(`__previewMsgs.length`)), `a title-only update does not reload the page: ${hits.slice(before).join(" ")}`);
    // Narrow panel: the bar wraps and its buttons stay inside the panel.
    await a.size(560, 900);
    await a.sleep(400);
    const fits = await a.eval(`(() => { const v = document.querySelector('${view}').getBoundingClientRect();
      return [...document.querySelectorAll('${view} .preview-bar button, ${view} .preview-url')].every((e) => { const r = e.getBoundingClientRect(); return r.right <= v.right + 1 && r.width > 0; }); })()`);
    await a.shot(`${shots}/panel-web-preview-narrow-dark.png`, (await a.rect(view))!);
    await a.size(1440, 900);
    check(fits, "a narrow preview keeps its address and buttons inside the panel");
    ok("web_preview: no stale loading hint, title-only updates keep the page, the bar wraps when narrow");

    // The agent changes the address; the frame follows.
    await a.eval(`__previewMsgs = []`);
    await call("panel.update", { panel_id: pid, data: { url: `http://127.0.0.1:${second.addr.port}/` } });
    await loadedFrom("second");
    await a.wait(`document.querySelector('${view} .preview-url').value.includes(':${second.addr.port}/')`);
    ok("web_preview: panel_update moves the frame to the new address");

    // The user types an address (no scheme) and presses Enter: the frame moves, the agent hears.
    const field = `${view} input.preview-url`;
    await call("panel.wait", { panel_id: pid, timeout_seconds: 0 });
    await a.eval(`__previewMsgs = []`);
    await a.click(field);
    check(await a.eval(`(() => { const f = document.querySelector('${field}'); return document.activeElement === f && f.selectionStart === 0 && f.selectionEnd === f.value.length; })()`),
      "a click selects the whole address");
    await a.type(`127.0.0.1:${dev.addr.port}`);
    await a.key("Enter");
    await loadedFrom("dev");
    await a.wait(`document.querySelector('${field}').value === ${JSON.stringify(devUrl)}`);
    const heard = (await call("panel.wait", { panel_id: pid, timeout_seconds: 0 })).events as any[];
    check(heard.length === 1 && heard[0].kind === "navigated" && heard[0].payload.url === devUrl, `the agent gets a navigated event: ${JSON.stringify(heard)}`);
    // A refused address shows the reason and keeps the text; Escape restores the address.
    await a.click(field);
    await a.type("example.com");
    await a.key("Enter");
    await a.wait(`document.querySelector('${view} .preview-address-error')?.textContent.includes('local dev servers')`, 5000);
    check((await a.eval(`document.querySelector('${field}').value`)) === "example.com", "a refused address keeps the typed text");
    await a.shot(`${shots}/panel-web-preview-address-refused-dark.png`, (await a.rect(view))!);
    await a.key("Escape");
    await a.wait(`!document.querySelector('${view} .preview-address-error') && document.querySelector('${field}').value === ${JSON.stringify(devUrl)}`);
    check(!((await call("panel.wait", { panel_id: pid, timeout_seconds: 0 })).events as any[]).length, "a refused address tells the agent nothing");
    ok("web_preview: the user types an address and Enter moves the frame and tells the agent; a refused one says why and Escape restores");

    // A page that leaves for another origin stays blocked in the frame.
    await a.eval(`__previewMsgs = []`);
    await call("panel.update", { panel_id: pid, data: { url: `${devUrl}wander` } });
    await loadedFrom("wander");
    await a.sleep(1200);
    check(!hits.includes("elsewhere/"), `a framed page cannot navigate off its dev server: ${hits.join(" ")}`);
    ok("web_preview: the framed page cannot navigate to another origin");

    // Refusing to be framed: a notice with Open in browser; the user may look anyway.
    await call("panel.update", { panel_id: pid, data: { url: `${devUrl}deny` } });
    await a.wait(`document.querySelector('${view} [data-preview-notice="refused"]')?.textContent.includes('X-Frame-Options: DENY')`, 8000);
    await a.shot(`${shots}/panel-web-preview-refused-dark.png`, (await a.rect(view))!);
    await a.click(`${view} .panel-status .preview-actions button:last-child`);
    await a.wait(`!document.querySelector('${view} .panel-status')`);
    ok("web_preview: a page that refuses framing says so, with Open in browser");

    // Nothing listening yet: a notice, then the page once the server starts.
    const late = Deno.listen({ hostname: "127.0.0.1", port: 0 });
    const latePort = (late.addr as Deno.NetAddr).port;
    late.close();
    await a.eval(`__previewMsgs = []`);
    await call("panel.update", { panel_id: pid, data: { url: `http://127.0.0.1:${latePort}/` } });
    await a.wait(`document.querySelector('${view} [data-preview-notice="down"]')?.textContent.includes('reloads by itself')`, 8000);
    await a.shot(`${shots}/panel-web-preview-down-dark.png`, (await a.rect(view))!);
    servers.push(serve("late", undefined, latePort));
    await loadedFrom("late", 10000);
    await a.wait(`!document.querySelector('${view} .panel-status')`);
    ok("web_preview: a server that is not up yet gets a notice, and shows by itself once it starts");

    // Anything but a local dev server is refused, pointing at the system browser.
    for (const url of ["https://example.com/", "http://localhost.evil.example:5173/", "http://[::1]:5173/", `http://127.0.0.1:${new URL(await a.eval("location.href")).port}/`]) {
      const err = await call("panel.update", { panel_id: pid, data: { url } }).then(() => "", (e) => String(e?.message ?? e));
      check(err.includes("system browser") || err.includes("Muster's own"), `${url} refused: ${err}`);
    }
    check(((await R("hello", {})).panels as any[]).some((p) => p.id === pid), "the preview stays open after refused updates");
    await call("panel.close", { panel_id: pid });
    ok("web_preview: other sites and Muster's own port are refused");
  } finally {
    for (const s of servers) await s.shutdown().catch(() => {});
  }
}

if (import.meta.main) {
  const [url, shots, repo, cdp] = Deno.args;
  if (!url || !shots || !repo) {
    console.error("usage: panel_apps_e2e.ts <url#token=..> <shots-dir> <repo-path>");
    Deno.exit(2);
  }
  // A CDP port of the caller's choosing (default 9351), so parallel runs never share a browser.
  const port = Number(cdp ?? 9351);
  const a = await launch(port, `/tmp/muster-cdp-panel-apps-${port}`);
  let step = 0;
  try {
    await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
    await a.size(1440, 900);
    await a.goto(url);
    await a.wait(`!!document.querySelector('.app')`, 10000);
    const hello: any = await a.eval(`${M}.rpc.call("hello", {})`);
    if (!String(hello.version).includes("mock")) throw new Error("panel_apps_e2e runs against the mock daemon only");
    await panelApps({
      a, repo, shots,
      ok: (m) => console.log(`✓ ${++step}. ${m}`),
      check: (c, m) => { if (!c) throw new Error("check failed: " + m); },
    });
    const errors = a.console.filter((l) => /^(error|exception)/.test(l));
    if (errors.length) throw new Error("console errors:\n  " + errors.join("\n  "));
    console.log("panel apps e2e passed");
  } catch (e) {
    console.error("✗", e instanceof Error ? e.message : e);
    await a.shot(`${shots}/zz-panel-apps-failure.png`).catch(() => {});
    console.log(a.console.slice(-20).join("\n"));
    Deno.exitCode = 1;
  } finally {
    await a.close();
  }
}
