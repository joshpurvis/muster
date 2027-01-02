// Links checks against the MOCK daemon (docs/UI.md "Links"): a shell prints a note's link as a
// hyperlink (OSC 8: the title only) and as Claude Code and Codex print Markdown links
// (`title (muster://…)`), then turns mouse reporting on. A click opens the closed note as a tab of
// the terminal's own group (never a new split, nor the group beside it), a link to a deleted note says so, no click reaches the program, and the clicks make
// no call but the ones that show something. Then a note's own links (`noteLinkChecks`): web and
// Muster addresses open on Ctrl+click, a plain click places the caret.
//
// Use an isolated mock repo with src/gui.rs (an empty file is enough).
//   deno task build:dev && MOCK_PORT=17761 deno task mock &
//   deno run --allow-net=127.0.0.1 --allow-run=chromium --allow-read=<shots> --allow-write=<shots>,/tmp \
//     dev/e2e_links.ts http://127.0.0.1:17761/#token=dev <shots-dir> <repo-path>
import { type Browser, launch } from "./cdp.ts";
import { noteTab } from "../src/layout/tree.ts";

const M = "globalThis.__muster";

export async function linkChecks(a: Browser, shots: string, ok: (m: string) => void, check: (c: unknown, m: string) => void) {
  // The test's own calls go around the recorder installed below.
  const R = (m: string, p: unknown): Promise<any> =>
    a.eval(`(globalThis.__rawCall ?? ${M}.rpc.call.bind(${M}.rpc))(${JSON.stringify(m)}, ${JSON.stringify(p)})`);
  const shot = async (name: string) => {
    await a.sleep(400);
    await a.shot(`${shots}/${name}.png`);
  };
  const sid: number = await a.eval(`${M}.windowSessions.value.find((s) => s.kind === 'shell')?.id ?? null`);
  check(sid, "a shell tab to print the links");
  // Every call the page makes from here on is recorded.
  await a.eval(`(() => { const r = ${M}.rpc; globalThis.__calls = []; globalThis.__input = 0;
    const call = r.call.bind(r); globalThis.__rawCall = call; r.call = (m, p) => { globalThis.__calls.push(m); return call(m, p); };
    const send = r.sendInput.bind(r); r.sendInput = (sid, d) => { globalThis.__input++; return send(sid, d); }; })()`);
  const note = await R("note.create", { title: "Pairs to review", body: "1. login + signup\n2. billing + receipts\n3. docs + help\n" });
  const tab = `.note-tab[data-tab-sid="${noteTab(note.id)}"]`;
  check(note.window_id === null, "the note starts closed");
  // A program's own hyperlink (OSC 8) to the note, what Claude Code and Codex print for
  // `[Pairs to review](muster://note/N)`, and a link to a note that was deleted. Then mouse
  // reporting goes on (as a TUI's would): a click on a link must not reach the program.
  const cmd = `clear; printf 'Your three pairs are in \\e]8;;muster://note/${note.id}\\e\\\\Pairs to review\\e]8;;\\e\\\\.\\n` +
    `Codex: Pairs to review (muster://note/${note.id})\\nOld: muster://note/99999\\n\\e[?1000h\\e[?1006h'\r`;
  await R("session.input", { id: sid, data: cmd });
  await a.wait(`(${M}.termText(${sid}) ?? '').includes('Old: muster://note/99999')`, 6000);
  await a.wait(`${M}.term(${sid}).modes.mouseTrackingMode !== 'none'`, 3000);
  await a.eval(`globalThis.__calls.length = 0; globalThis.__input = 0`);

  /** Viewport pixel centre of the first `text` after `marker` on the row that holds `marker`. */
  const at = async (marker: string, text: string): Promise<[number, number]> =>
    await a.eval(`(() => {
      const t = ${M}.term(${sid}); const b = t.buffer.active;
      for (let y = b.viewportY; y < b.viewportY + t.rows; y++) {
        const line = b.getLine(y).translateToString(true);
        const m = line.indexOf(${JSON.stringify(marker)});
        if (m < 0) continue;
        const index = line.indexOf(${JSON.stringify(text)}, m);
        if (index < 0) continue;
        const col = index + Math.min(2, ${text.length - 1});
        const scr = t.element.querySelector('.xterm-screen').getBoundingClientRect();
        const w = scr.width / t.cols, h = scr.height / t.rows;
        return [scr.x + (col + 0.5) * w, scr.y + (y - b.viewportY + 0.5) * h];
      }
      return null;
    })()`);
  const clickLink = async (marker: string, text: string, name?: string) => {
    const [x, y] = await at(marker, text);
    await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: x - 3, y });
    await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await a.sleep(300);
    if (name) await shot(name);
    await a.clickAt(x, y);
  };

  /** How many groups the window shows, and whether tab `id` is in the terminal's group. */
  const groups = (): Promise<number> => a.eval(`document.querySelectorAll('.pane').length`);
  const inTerminalGroup = (id: number): Promise<boolean> => a.eval(`(() => {
    const g = (id) => document.querySelector('[data-tab-sid="' + id + '"]')?.closest('.pane') ?? null;
    return g(${id}) !== null && g(${id}) === g(${sid});
  })()`);

  // ---- a hyperlink (OSC 8): the title alone; a plain click opens the closed note in the
  // terminal's own group, not in a new split beside it
  const before = await groups();
  check(before === 1, `one group to start with (${before})`);
  await clickLink("Your three pairs", "Pairs to review", "links-1-hover-hyperlink");
  await a.wait(`${M}.notes.value.get(${note.id})?.window_id != null && !!document.querySelector('${tab}.active')`, 5000);
  check((await R("note.get", { id: note.id })).beside === sid, "opened from the terminal that showed the link (its channel)");
  check(await inTerminalGroup(noteTab(note.id)), "the note opened as a tab of the terminal's group");
  check((await groups()) === 1, "no new split");
  await a.wait(`document.querySelector('textarea.note-text')?.value.includes('billing + receipts')`, 4000);
  await shot("links-2-note-opened");
  ok("a click on a hyperlinked title (OSC 8) opened the closed note in the terminal's own group, no new split; mouse reporting was on");

  // ---- an agent's note keeps the only group the only one; dragged to its edge, it has its own.
  // The text form Claude Code and Codex print: the address in the text is a link too. With that
  // second group to the right, the link's note still joins the terminal's group, not that one.
  await R("note.close", { id: note.id });
  await a.wait(`${M}.notes.value.get(${note.id})?.window_id == null && !document.querySelector('${tab}')`, 4000);
  const side = await R("note.create", { title: "Side note", body: "opened by an agent\n" });
  await R("note.open", { id: side.id, window_id: await a.eval(`${M}.windowId.value`), beside: sid });
  const sideTab = `[data-tab-sid="${noteTab(side.id)}"]`;
  await a.wait(`!!document.querySelector('.tab.active${sideTab}')`, 4000);
  check((await groups()) === 1 && await inTerminalGroup(noteTab(side.id)), "the agent's note opened as a tab of the only group");
  const from = (await a.rect(sideTab))!, only = (await a.rect("[data-pane-body]"))!;
  await a.drag([from.x + 20, from.y + from.h / 2], [only.x + only.w - 20, only.y + only.h / 2]);
  await a.wait(`document.querySelectorAll('.pane').length === 2`, 4000);
  check(!(await inTerminalGroup(noteTab(side.id))), "dragged out, the agent's note sits in its own group, right of the terminal");
  await clickLink("Codex:", "muster://note/", "links-1b-hover-text-link");
  await a.wait(`${M}.notes.value.get(${note.id})?.window_id != null && !!document.querySelector('${tab}.active')`, 4000);
  check(await inTerminalGroup(noteTab(note.id)), "the note joined the terminal's group, not the group beside it");
  check((await groups()) === 2, "no third group");
  await shot("links-2b-same-group");
  await R("note.close", { id: side.id });
  await a.wait(`document.querySelectorAll('.pane').length === 1`, 4000);
  ok("a click on the address in `Pairs to review (muster://note/N)` opens the closed note again, in the terminal's group with another group beside it");

  // ---- a link to a note that is gone: a short message, nothing else. Pressed where the pointer
  // already is, with no move first (a link printed under a pointer that stays put). The note is
  // the selected tab of the terminal's group now: the terminal's tab first.
  await a.click(`.tab[data-tab-sid="${sid}"]`);
  await a.wait(`!!document.querySelector('.tab.active[data-tab-sid="${sid}"]')`, 3000);
  const [ox, oy] = await at("Old:", "muster://note/");
  await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x: ox, y: oy, button: "left", clickCount: 1, buttons: 1 });
  await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: ox, y: oy, button: "left", clickCount: 1 });
  await a.wait(`[...document.querySelectorAll('.toast')].some((t) => t.textContent.includes('Note 99999 no longer exists'))`, 3000);
  await shot("links-3-gone");
  ok("a link to a deleted note shows a short message");

  // ---- the clicks made no call but showing the note
  const calls: string[] = await a.eval(`globalThis.__calls`);
  check((await a.eval(`globalThis.__input`)) === 0, "no click reached the program, though it asked for mouse reports");
  // Showing a note: open it (in this window, from the terminal), save the layout and the recent
  // items, mark the task read, fit the terminals. Nothing that types, approves, starts or stops.
  const showing = new Set([
    "note.open", "note.set_channel", "window.raise", "window.focused", "note.get",
    "window.set_layout", "prefs.set", "channel.mark_read", "session.resize",
  ]);
  check(calls.every((m) => showing.has(m)), `only calls that show something: ${calls.join(", ")}`);
  check(calls.includes("note.open"), `the note was opened: ${calls.join(", ")}`);
  const after = await R("note.get", { id: note.id });
  check(after.body === note.body && after.rev === note.rev, "the note's text is unchanged");
  ok(`the clicks only showed things (${calls.join(", ")})`);

  // ---- a hyperlink (OSC 8) to a web address, as Antigravity prints a Markdown link: a plain
  // click opens it in the browser at once, the address given to `open` (the native window hands
  // only that address to the system browser), with no question first. Hovering shows the address.
  // A `javascript:` hyperlink does nothing.
  await a.eval(`globalThis.__opened = []; globalThis.open = (...args) => { globalThis.__opened.push(args); return null; };
    globalThis.__asked = 0; globalThis.confirm = () => { globalThis.__asked++; return true; }`);
  const web = `clear; printf 'Docs: \\e]8;;https://example.org/guide\\e\\\\the guide\\e]8;;\\e\\\\.\\n` +
    `Bad: \\e]8;;javascript:alert(1)\\e\\\\click me\\e]8;;\\e\\\\.\\n` +
    `Fake: \\e]8;;https://docs.example@other.example/\\e\\\\the docs\\e]8;;\\e\\\\.\\n'\r`;
  await R("session.input", { id: sid, data: web });
  await a.wait(`(${M}.termText(${sid}) ?? '').includes('Fake: the docs')`, 6000);
  const termEl = `document.querySelector('.term-el[data-sid="${sid}"]')`;
  await a.eval("globalThis.__input = 0");
  await clickLink("Docs:", "the guide", "links-4-hover-web-hyperlink");
  check(await a.eval(`${termEl}.title`) === "https://example.org/guide", "hovering a web hyperlink shows its address");
  await a.wait(`globalThis.__opened.length === 1`, 3000);
  check((await a.eval("globalThis.__input")) === 0, "web OSC link sends no mouse reports");
  const webOpened: unknown[][] = await a.eval(`globalThis.__opened`);
  check(
    webOpened[0][0] === "https://example.org/guide" && webOpened[0][1] === "_blank" && webOpened[0][2] === "noopener,noreferrer",
    `opened: ${JSON.stringify(webOpened)}`,
  );
  check((await a.eval(`globalThis.__asked`)) === 0, "no question before opening");
  ok("a plain click on a web hyperlink (OSC 8) opens its address in the browser at once; hovering shows the address");
  await clickLink("Bad:", "click me");
  await a.sleep(300);
  check((await a.eval(`globalThis.__opened.length`)) === 1, "a javascript: hyperlink opens nothing");
  check(!(await a.eval(`${termEl}.title`)), "no address tooltip on a javascript: hyperlink");
  ok("a javascript: hyperlink does nothing");
  // A middle-click (paste) on the web hyperlink opens nothing; nor does any click on an address
  // whose user name reads as another host (`https://docs.example@other.example/`).
  const [gx, gy] = await at("Docs:", "the guide");
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: gx, y: gy });
  await a.sleep(200);
  await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x: gx, y: gy, button: "middle", clickCount: 1, buttons: 4 });
  await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: gx, y: gy, button: "middle", clickCount: 1 });
  await clickLink("Fake:", "the docs");
  await a.sleep(300);
  check((await a.eval(`globalThis.__opened.length`)) === 1, "a middle-click, or a click on a user-name address, opens nothing");
  check(!(await a.eval(`${termEl}.title`)), "no address tooltip on a user-name address");
  ok("a middle-click on a web hyperlink, and a hyperlink with a user name before its host, open nothing");
  // More output under the same mouse protocol. Feed xterm directly so wrapping is by its
  // actual columns, and the test doesn't interpolate paths into a shell command.
  const cwd: string = await a.eval(`${M}.windowSessions.value.find((s) => s.id === ${sid}).cwd`);
  const file = cwd + "/src/gui.rs";
  const osc = (uri: string, label: string) => `\x1b]8;;${uri}\x1b\\${label}\x1b]8;;\x1b\\`;
  const editor = "vscode://file" + file + ":10:2";
  const cols = await a.eval(`${M}.term(${sid}).cols`);
  const launcher = await Deno.makeTempFile({ suffix: ".desktop" });
  const chunk = [
    "\x1b[2J\x1b[HFile: " + osc("file://localhost" + file + "?q#L10-L20", "source file"),
    "Code: " + osc(editor, "open editor"),
    "Relative: src/gui.rs:42:7 and absent/fake.rs",
    "Absolute: " + file + "#L10",
    "Folder: ./src",
    "Lost: " + osc("file:///missing-muster-file.rs", "lost source"),
    "Web: https://example.org/manual.",
    " ".repeat(cols - 11) + "https://example.org/wrapped",
    " ".repeat(cols - 11) + "muster://note/99998",
    "Missing: absent/fake.rs",
    "Local: " + osc("muster://note/99997", "old note"),
    "Home: ~/",
    "Cold: and/or v2/api",
    "Blocked: " + osc("file://" + launcher, "desktop entry"),
    "Extension: " + osc("vscode://ext/action", "unsafe command"),
  ].join("\r\n");
  await a.eval(`(() => {
    globalThis.__targets = []; globalThis.__copied = []; globalThis.__input = 0;
    navigator.clipboard.writeText = async (text) => { globalThis.__copied.push(text); };
    const r = ${M}.rpc, call = r.call.bind(r);
    r.call = (m, p) => { if (m === "link.open") globalThis.__targets.push(p.target); return call(m, p); };
    ${M}.term(${sid}).write(${JSON.stringify(chunk)});
  })()`);
  await a.wait(`(${M}.termText(${sid}) ?? '').includes('Local: old note')`);
  check(await a.eval(`${M}.term(${sid}).modes.mouseTrackingMode !== "none"`), "mouse reporting still on");

  const pressOnly = async (marker: string, text: string, modifiers = 0) => {
    const [x, y] = await at(marker, text);
    await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1, buttons: 1, modifiers });
    await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1, modifiers });
  };
  const target = async (n: number, path: string) => {
    await a.wait(`globalThis.__targets.length === ${n}`, 3000);
    const actual = await a.eval(`globalThis.__targets.at(-1)`);
    check(actual === path, `target ${n}: ${actual} (expected ${path})`);
  };
  const title = async (expected: string) => {
    const actual = await a.eval(`${termEl}.title`);
    check(actual === expected, `tooltip: ${actual} (expected ${expected})`);
  };
  await pressOnly("Code:", "open editor");
  await target(1, editor);
  await pressOnly("Local:", "old note");
  await a.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes('Note 99997'))`);
  await pressOnly("File:", "source file");
  await target(2, file);
  ok("without a mousemove, OSC editor, Muster and file links open from the clicked cell");

  await clickLink("File:", "source file", "links-5-file");
  await title(file + "#L10-L20");
  await target(3, file);
  const [rx, ry] = await at("Relative:", "src/gui.rs");
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: rx, y: ry });
  await a.wait(`${termEl}.title === ${JSON.stringify(file + ":42:7")}`);
  await a.sleep(3100); // Longer than the path cache's TTL.
  await pressOnly("Relative:", "src/gui.rs");
  await target(4, file);
  ok("a verified path stays clickable while the pointer rests over the tooltip");
  await clickLink("Absolute:", file);
  await title(file + "#L10");
  await target(5, file);
  await clickLink("Code:", "open editor");
  await title(editor);
  await target(6, editor);
  await clickLink("Lost:", "lost source");
  await a.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes('File or folder not found: /missing-muster-file.rs'))`);
  check((await a.eval("globalThis.__targets.length")) === 6, "missing file never launched");
  ok("file URIs, editor URIs and verified paths show the full destination and preserve location hints");

  await clickLink("Web:", "https://");
  await title("https://example.org/manual");
  await clickLink("mple.org/wrapped", "wrapped");
  await title("https://example.org/wrapped");
  check(await a.eval(`globalThis.__opened.slice(-2).map(o => o[0]).join(" ") === "https://example.org/manual https://example.org/wrapped"`),
    "plain and wrapped web addresses open in the browser once each");
  await clickLink("te/99998", "99998");
  await title("muster://note/99998");
  await a.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes('Note 99998'))`);
  check((await a.eval("globalThis.__input")) === 0, "no TUI press or release on any link kind");
  check(!(await a.eval(`${M}.term(${sid}).hasSelection()`)), "no stray selection");
  ok("plain and wrapped web and Muster links work on a plain click without sending mouse reports");

  const opened = await a.eval("globalThis.__opened.length");
  for (const mod of [2, 4]) await pressOnly("Web:", "https://", mod);
  check((await a.eval("globalThis.__opened.length")) === opened + 2, "Ctrl and Meta each open the web link once");
  check((await a.eval("globalThis.__input")) === 0, "modified link clicks don't reach the TUI");
  ok("Ctrl-click and Command-click open web links even without a preceding move");

  const menu = async (marker: string, text: string, openLabel: string, copyLabel: string, index: number) => {
    const [x, y] = await at(marker, text);
    await a.clickAt(x, y, { button: "right" });
    await a.wait(`!!document.querySelector(".menu-item")`);
    const labels = await a.eval(`[...document.querySelectorAll(".menu-label")].slice(0,2).map(e => e.textContent)`);
    check(labels[0] === openLabel && labels[1] === copyLabel, "menu actions: " + labels.join(", "));
    if (index === 0) await shot("links-6-menu");
    await a.click(`.menu-item:nth-child(${index + 1})`);
    await a.wait(`!document.querySelector(".menu-item")`);
  };
  await menu("File:", "source file", "Open file", "Copy full path", 1);
  await menu("Relative:", "src/gui.rs", "Open file", "Copy full path", 1);
  await menu("Code:", "open editor", "Open link", "Copy link", 1);
  await menu("Local:", "old note", "Open in Muster", "Copy link", 1);
  check(JSON.stringify(await a.eval("globalThis.__copied")) === JSON.stringify([file, file, editor, "muster://note/99997"]), "copied path and URIs");
  await menu("Folder:", "./src", "Open folder", "Copy full path", 0);
  await target(7, cwd + "/src");
  check((await a.eval("globalThis.__input")) === 0, "right click menu sends no mouse reports");
  ok("context menu copies full paths and URIs, opens folders and keeps mouse reports out of the TUI");

  const home = (await R("hello", {})).home;
  await clickLink("Home:", "~/");
  await target(8, home + "/");
  await title(home + "/");
  const [sx, sy] = await at("Relative:", "src/gui.rs");
  await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x: sx, y: sy, button: "left", buttons: 1, modifiers: 8, clickCount: 1 });
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: sx + 40, y: sy, button: "left", buttons: 1, modifiers: 8 });
  await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: sx + 40, y: sy, button: "left", modifiers: 8, clickCount: 1 });
  await a.wait(`${M}.term(${sid}).hasSelection()`);
  check((await a.eval("globalThis.__targets.length")) === 8, "Shift drag selects without opening");
  await a.eval(`${M}.term(${sid}).clearSelection(); globalThis.__input = 0`);
  ok("home-relative paths resolve and Shift-drag selects link text");
  await clickLink("Blocked:", "desktop entry");
  await a.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes("Refused to open executable") && t.textContent.includes("Copy full path"))`);
  await menu("Blocked:", "desktop entry", "Open file", "Copy full path", 1);
  check((await a.eval("globalThis.__copied.at(-1)")) === launcher, "blocked launchers remain copyable");
  await Deno.remove(launcher);
  await clickLink("Extension:", "unsafe command");
  await title("");
  check((await a.eval("globalThis.__targets.length")) === 8, "launcher and editor extension were never sent to the opener");
  ok("launchers show a refusal, Copy full path still works and extension actions are ignored");

  // Listen inside the capture handler's boundary. Synthetic replay would be untrusted.
  await a.eval(`(() => {
    globalThis.__input = 0; globalThis.__mouse = [];
    const t = ${M}.term(${sid}).element;
    for (const type of ["mousedown", "mouseup"]) t.addEventListener(type, ev => globalThis.__mouse.push(ev.isTrusted), { capture: true, once: true });
  })()`);
  await pressOnly("Cold:", "and/or");
  await a.wait("globalThis.__input >= 2");
  check(await a.eval("globalThis.__mouse.length === 2 && globalThis.__mouse.every(Boolean)"), "xterm got the original events on unverified prose");
  ok("uncached path-shaped prose receives the original mouse events");
  await a.eval("globalThis.__input = 0");
  const [mx, my] = await at("Missing:", "absent/fake.rs");
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: mx, y: my });
  await a.sleep(200);
  await title("");
  check(!(await a.eval(`${termEl}.querySelector(".xterm-cursor-pointer")`)), "missing path has no link decoration");
  await a.clickAt(mx, my);
  await a.wait("globalThis.__input >= 2");
  check((await a.eval("globalThis.__targets.length")) === 8, "missing path is ordinary text");
  await a.wait(`[...document.querySelectorAll('.toast')].some(t => t.textContent.includes("No file or folder found at absent/fake.rs"))`);
  ok("a missing plain path is left to the terminal, and a click on it says no file was found");

  // Disable mouse tracking so xterm's normal second press selects a word.
  await a.eval(`${M}.term(${sid}).write("\\x1b[?1000l\\x1b[?1006l")`);
  await a.wait(`${M}.term(${sid}).modes.mouseTrackingMode === "none"`);
  const [wx, wy] = await at("Web:", "example");
  await a.clickAt(wx, wy, { count: 2 });
  await a.wait(`${M}.term(${sid}).hasSelection()`);
  check((await a.eval("globalThis.__opened.length")) === opened + 3, "double-click opens only once");
  ok("the second click selects the word in xterm without opening the link again");
}

/** Links in a note's text: hovering one says what Ctrl+click opens, Ctrl underlines it, Ctrl+click
 * opens it (a web address through `window.open`, recorded here; a Muster address in Muster), and a
 * plain click only places the caret. The note's font is monospace and its lines don't wrap here,
 * so a character's place is its line and column times the cell size. */
export async function noteLinkChecks(a: Browser, shots: string, ok: (m: string) => void, check: (c: unknown, m: string) => void) {
  const R = (m: string, p: unknown): Promise<any> =>
    a.eval(`(globalThis.__rawCall ?? ${M}.rpc.call.bind(${M}.rpc))(${JSON.stringify(m)}, ${JSON.stringify(p)})`);
  const shot = async (name: string) => {
    await a.sleep(300);
    await a.shot(`${shots}/${name}.png`);
  };
  const target = await R("note.create", { title: "Release checklist", body: "1. tag\n2. notes\n" });
  const body = [
    "Links for the release:",
    "- Guide: https://example.org/guide.",
    "- Board (https://example.org/board?tab=open) and muster://note/" + target.id,
    "- Old: muster://note/99999",
    "Plain text after the links.",
  ].join("\n");
  const note = await R("note.create", { title: "Release links", body });
  const here = await a.eval(`${M}.windowId.value`);
  // Opened as an agent's `note_open` does: a tab of the window's only group.
  const shell: number = await a.eval(`${M}.windowSessions.value.find((s) => s.kind === 'shell')?.id ?? null`);
  await R("note.open", { id: note.id, window_id: here, beside: shell });
  const tab = `.note-tab[data-tab-sid="${noteTab(note.id)}"]`;
  await a.wait(`!!document.querySelector('${tab}')`, 4000);
  await a.click(tab);
  const ta = `textarea.note-text[data-note-id="${note.id}"]`;
  await a.wait(`document.querySelector('${ta}')?.value.includes('Plain text after')`, 4000);
  await a.eval(`globalThis.__opened = []; globalThis.open = (...args) => { globalThis.__opened.push(args); return null; }`);

  /** Viewport centre of character `col` (0-based) on line `line` of the note. */
  const at = async (line: number, col: number): Promise<[number, number]> =>
    await a.eval(`(() => {
      const el = document.querySelector('${ta}'); const cs = getComputedStyle(el);
      const m = document.createElement('span'); m.style.whiteSpace = 'pre';
      for (const p of ['fontFamily', 'fontSize', 'fontWeight', 'letterSpacing']) m.style[p] = cs[p];
      m.textContent = '0'.repeat(100); document.body.append(m);
      const w = m.getBoundingClientRect().width / 100, h = parseFloat(cs.lineHeight); m.remove();
      const r = el.getBoundingClientRect();
      return [r.left + el.clientLeft + parseFloat(cs.paddingLeft) + (${col} + 0.5) * w,
        r.top + el.clientTop + parseFloat(cs.paddingTop) + (${line} + 0.5) * h - el.scrollTop];
    })()`);
  const lines = body.split("\n");
  const colOf = (line: number, text: string) => lines[line].indexOf(text);
  const CTRL = 2;
  const move = async (x: number, y: number, modifiers = 0) => {
    await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, modifiers });
    await a.sleep(120);
  };
  const ctrlKey = async (down: boolean) => {
    await a.send("Input.dispatchKeyEvent", {
      type: down ? "rawKeyDown" : "keyUp", key: "Control", code: "ControlLeft", windowsVirtualKeyCode: 17,
      modifiers: down ? CTRL : 0,
    });
    await a.sleep(120);
  };
  const press = async (x: number, y: number, modifiers = 0) => {
    await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1, buttons: 1, modifiers });
    await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1, modifiers });
    await a.sleep(150);
  };
  const hint = () => a.eval(`document.querySelector('.note-link-hint')?.textContent ?? ''`);
  const lineCount = () => a.eval(`document.querySelectorAll('.note-link-lines > div').length`);
  const opened = (): Promise<unknown[][]> => a.eval(`globalThis.__opened`);
  const sel = (): Promise<[number, number]> => a.eval(`(() => { const el = document.querySelector('${ta}'); return [el.selectionStart, el.selectionEnd]; })()`);

  // ---- hover without Ctrl: the status line says what Ctrl+click opens; nothing is underlined
  const [gx, gy] = await at(1, colOf(1, "example.org/guide"));
  await move(gx - 4, gy);
  await move(gx, gy);
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').includes('https://example.org/guide')`, 2000);
  check((await hint()).startsWith("Ctrl+click to open https://example.org/guide"), `hint: ${await hint()}`);
  check(!(await hint()).includes("guide."), "the full stop after the address isn't part of it");
  check((await lineCount()) === 0, "no underline without Ctrl");
  await shot("note-links-1-hover");
  ok("hovering an address in a note says Ctrl+click opens it (the full stop after it left out)");

  // ---- Ctrl down where the pointer rests: underlined, pointer cursor
  await ctrlKey(true);
  await a.wait(`document.querySelectorAll('.note-link-lines > div').length === 1`, 2000);
  check(await a.eval(`document.querySelector('${ta}').classList.contains('on-link')`), "pointer cursor over the link with Ctrl down");
  check((await hint()).startsWith("Click to open https://example.org/guide"), `hint with Ctrl: ${await hint()}`);
  await shot("note-links-2-ctrl-hover");
  ok("pressing Ctrl over the address underlines it and shows the pointer");

  // ---- Ctrl+click opens it in the browser; the caret stays where it was and the text is unchanged
  await a.eval(`(() => { const el = document.querySelector('${ta}'); el.focus(); el.setSelectionRange(3, 3); })()`);
  await press(gx, gy, CTRL);
  let o = await opened();
  check(o.length === 1 && o[0][0] === "https://example.org/guide" && o[0][1] === "_blank", `opened: ${JSON.stringify(o)}`);
  check(String(o[0][2]).includes("noopener"), "opened without a way back to Muster (noopener)");
  check(JSON.stringify(await sel()) === "[3,3]", `caret kept: ${JSON.stringify(await sel())}`);
  await ctrlKey(false);
  await a.wait(`document.querySelectorAll('.note-link-lines > div').length === 0`, 2000);
  ok("Ctrl+click on a web address opens it in the browser; the caret doesn't move");

  // ---- the full stop after it, with Ctrl: no link
  const [dx, dy] = await at(1, colOf(1, "guide.") + 5);
  await press(dx, dy, CTRL);
  check((await opened()).length === 1, "Ctrl+click on the full stop after an address opens nothing");
  // ---- past the end of the line beside it: no link either
  const [ex, ey] = await at(1, lines[1].length + 6);
  await press(ex, ey, CTRL);
  check((await opened()).length === 1, "Ctrl+click past the line's end opens nothing");
  ok("Ctrl+click beside an address (its full stop, past the line's end) opens nothing");

  // ---- a plain click on the address places the caret in it and opens nothing
  await press(gx, gy);
  const [s0, s1] = await sel();
  const start = body.indexOf("https://example.org/guide");
  check(s0 === s1 && s0 > start && s0 < start + 25, `caret in the address: ${s0},${s1}`);
  check((await opened()).length === 1, "a plain click opens nothing");
  ok("a plain click on an address places the caret in it, as in any text");

  // ---- an address in brackets, with a query: the bracket isn't part of it
  const [bx, by] = await at(2, colOf(2, "example.org/board") + 3);
  await press(bx, by, CTRL);
  o = await opened();
  check(o.length === 2 && o[1][0] === "https://example.org/board?tab=open", `opened: ${JSON.stringify(o)}`);
  ok("Ctrl+click on `(https://…?tab=open)` opens the address without the brackets");

  // ---- a Muster address opens what it names, in Muster (no browser)
  await a.eval(`globalThis.__calls = []`);
  const [mx, my] = await at(2, colOf(2, "muster://note/") + 4);
  await move(mx, my, CTRL);
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').includes('Release checklist')`, 2000);
  await shot("note-links-3-muster-hover");
  await press(mx, my, CTRL);
  const ttab = `.note-tab[data-tab-sid="${noteTab(target.id)}"]`;
  await a.wait(`!!document.querySelector('${ttab}.active')`, 4000);
  check(await a.eval(`document.querySelector('${ttab}').closest('.pane') === document.querySelector('${tab}').closest('.pane')`),
    "the linked note opened in the group of the note that links it");
  check((await opened()).length === 2, "a Muster address doesn't go to the browser");
  ok("Ctrl+click on muster://note/N opens that note in Muster (status line named it by title)");

  // ---- a link to a note that is gone: the short message
  await a.click(tab);
  await a.wait(`!!document.querySelector('${tab}.active')`, 3000);
  const [qx, qy] = await at(3, colOf(3, "muster://note/") + 4);
  await move(qx, qy, CTRL);
  await press(qx, qy, CTRL);
  await a.wait(`[...document.querySelectorAll('.toast')].some((t) => t.textContent.includes('Note 99999 no longer exists'))`, 3000);
  ok("Ctrl+click on a link to a deleted note says it no longer exists");

  const after = await R("note.get", { id: note.id });
  check(after.body === body, "the note's text is unchanged by the clicks");
  ok("the note's text is unchanged");

  // ---- a Ctrl press that turns into a drag, even one back onto the link, opens nothing
  await a.send("Input.dispatchMouseEvent", { type: "mousePressed", x: gx, y: gy, button: "left", clickCount: 1, buttons: 1, modifiers: CTRL });
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: gx + 40, y: gy, buttons: 1, modifiers: CTRL });
  await a.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: gx + 2, y: gy, buttons: 1, modifiers: CTRL });
  await a.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: gx + 2, y: gy, button: "left", clickCount: 1, modifiers: CTRL });
  await a.sleep(150);
  check((await opened()).length === 2, "a Ctrl press dragged away and back opens nothing");
  ok("a Ctrl press that becomes a drag opens nothing");

  // ---- the keyboard: the caret in an address names it in the status line; Ctrl+Enter opens it
  await a.eval(`(() => { const el = document.querySelector('${ta}'); el.focus();
    const at = el.value.indexOf('example.org/board'); el.setSelectionRange(at, at); })()`);
  await a.key("Right");
  await move(10, 10);
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').startsWith('Ctrl+Enter to open https://example.org/board?tab=open')`, 2000);
  await shot("note-links-4-caret");
  await a.key("Ctrl+Enter");
  o = await opened();
  check(o.length === 3 && o[2][0] === "https://example.org/board?tab=open", `Ctrl+Enter opened: ${JSON.stringify(o)}`);
  check((await a.eval(`document.querySelector('${ta}').value`)) === body, "Ctrl+Enter typed no new line");
  check(
    (await a.eval(`document.getElementById(document.querySelector('${ta}').getAttribute('aria-describedby'))?.textContent ?? ''`))
      .includes("Ctrl+Enter or Ctrl+click"),
    "the editor tells screen readers how links open",
  );
  ok("with the caret in an address, the status line names it and Ctrl+Enter opens it");

  // ---- an agent changes the address under a resting pointer with Ctrl down: the status line follows
  await move(gx, gy, CTRL);
  await ctrlKey(true);
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').includes('https://example.org/guide')`, 2000);
  const cur = await R("note.get", { id: note.id });
  await R("note.write", { id: note.id, base_rev: cur.rev, body: body.replace("https://example.org/guide", "https://example.net/other") });
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').includes('https://example.net/other')`, 3000);
  await ctrlKey(false);
  ok("an agent's change under the pointer updates what the status line says opens");

  // ---- a narrow window: the instruction stays whole, the address is cut short
  // The sidebar and the task rail take 550px. Leave the guide on one row for at(), but
  // keep the editor itself narrower than 420px (asserted below).
  await a.size(940, 700);
  await a.sleep(400);
  const [nx, ny] = await at(1, "- Guide: https://".length + 2);
  await move(nx - 4, ny);
  await move(nx, ny);
  await a.wait(`(document.querySelector('.note-link-hint')?.textContent ?? '').startsWith('Ctrl+click to open')`, 2000);
  const how = await a.eval(`(() => { const h = document.querySelector('.note-link-hint .how'); return h.scrollWidth <= h.clientWidth + 1 && h.getBoundingClientRect().width > 0; })()`);
  check(how, "the instruction fits in a narrow note");
  check(await a.eval(`document.querySelector('${ta}').clientWidth < 420`), "the note is narrow");
  await shot("note-links-5-narrow");
  await a.size(1440, 900);
  ok("in a narrow note the status line keeps “Ctrl+click to open” whole");
}

if (import.meta.main) {
  const [url, shots, repo] = Deno.args;
  if (!url || !shots || !repo) {
    console.error("usage: e2e_links.ts <url#token=..> <shots-dir> <repo-path>");
    Deno.exit(2);
  }
  let step = 0;
  const ok = (msg: string) => console.log(`✓ ${++step}. ${msg}`);
  const check = (cond: unknown, msg: string) => {
    if (!cond) throw new Error("FAILED: " + msg);
  };
  const listener = Deno.listen({ hostname: "127.0.0.1", port: 0 });
  const port = listener.addr.port;
  listener.close();
  const profile = await Deno.makeTempDir({ prefix: "muster-cdp-links-" });
  const a = await launch(port, profile);
  try {
    await a.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
    await a.size(1440, 900);
    await a.goto(url);
    await a.wait(`!!document.querySelector('.app')`, 10000);
    const hello: any = await a.eval(`${M}.rpc.call("hello", {})`);
    if (!String(hello.version).includes("mock")) throw new Error("link checks run against the mock daemon");
    if (!(await a.eval(`${M}.windowSessions.value.length`))) {
      await a.wait(`!!document.querySelector('.empty-window')`);
      await a.eval(`(() => { const i = document.querySelector('.empty-window input');
        const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
        set.call(i, ${JSON.stringify(repo)}); i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await a.click(".empty-window .launch-btn:nth-child(3)");
      await a.wait(`${M}.windowSessions.value.length === 1 && !!document.querySelector('.pane .xterm')`, 8000);
    }
    await linkChecks(a, shots, ok, check);
    // Keep the longest line in the note on one row even with the task rail visible.
    await a.size(1760, 900);
    await noteLinkChecks(a, shots, ok, check);
    // Model the native initialization script before the UI loads. Exercise both
    // versions against the same page without starting a real desktop application.
    await a.send("Page.addScriptToEvaluateOnNewDocument", { source: `
      window.__musterNative = { ipc: 4, secret: "mock-window" };
      window.__messages = [];
      window.ipc = { postMessage(body) { const m = JSON.parse(body); if (m.open) window.__messages.push(m); } };
    ` });
    await a.send("Page.reload");
    await a.wait(`!!window.__messages && !!${M}?.windowSessions.value.length && !!document.querySelector('.tab')`);
    const sid = await a.eval(`${M}.windowSessions.value.find(s => s.kind === "shell").id`);
    // The notes share the terminal's group: its tab comes back to the front.
    await a.click(`.tab[data-tab-sid="${sid}"]`);
    await a.wait("!!document.querySelector('.pane .xterm-screen')");
    await a.wait(`!!${M}.term(${sid})?.element?.getBoundingClientRect().width`);
    await a.eval(`(() => {
      const r = ${M}.rpc, call = r.call.bind(r);
      window.__fallback = [];
      r.call = (m, p) => { if (m === "link.open") window.__fallback.push(p.target); return call(m, p); };
      ${M}.term(${sid}).write("\\x1b[2J\\x1b[Hhttps://bücher.de/native");
    })()`);
    await a.wait(`${M}.term(${sid}).buffer.active.getLine(${M}.term(${sid}).buffer.active.viewportY).translateToString(true).startsWith("https://bücher.de/native")`);
    const screen = await a.rect(`.term-el[data-sid="${sid}"] .xterm-screen`);
    if (!screen) throw new Error("missing native test terminal");
    await a.clickAt(screen.x + 20, screen.y + 8);
    await a.wait('window.__messages.length === 1');
    check(await a.eval('window.__messages[0].open === "https://xn--bcher-kva.de/native" && window.__messages[0].secret === "mock-window" && !window.__fallback.length'), "authenticated native open");
    await a.eval("window.__musterNative.ipc = 3");
    await a.clickAt(screen.x + 20, screen.y + 8);
    await a.wait('window.__fallback[0] === "https://xn--bcher-kva.de/native" && window.__messages.length === 1');
    ok("native IPC 4 sends authenticated opens and IPC 3 uses the daemon fallback, both with ASCII IDN hosts");
    const errors = a.console.filter((l) => /^(error|exception)/.test(l));
    if (errors.length) throw new Error("console errors:\n  " + errors.join("\n  "));
    console.log("link checks passed");
  } catch (e) {
    await a.shot(`${shots}/links-zz-failure.png`).catch(() => {});
    console.error(a.console.slice(-20).join("\n"));
    throw e;
  } finally {
    await a.close();
    // Chromium children may still be flushing their profile after the parent exits.
    await a.sleep(300);
    await Deno.remove(profile, { recursive: true }).catch((err) => console.warn("Profile cleanup:", err));
  }
}
