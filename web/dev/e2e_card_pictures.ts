// Against a fresh isolated mock: <mock URL> <shots dir> [--before].
// --before exercises the same focused crops in the saved pre-viewer build.
// --pixels-only checks existing shot:desktop PNGs. Chromium decodes the captured pixels;
// checking the live DOM or a Chromium rendering cannot detect WebKitGTK's overlay scrollbars.
import { launch } from "./cdp.ts";

const [url, shots, flag] = Deno.args;
if (!url || !shots || new URL(url).hostname !== "127.0.0.1" || new URL(url).port === "7433") {
  throw new Error("Pass an isolated loopback mock URL and a screenshot directory");
}
const before = flag === "--before";
await Deno.mkdir(shots, { recursive: true });
const socket = Deno.listen({ hostname: "127.0.0.1", port: 0 });
const port = socket.addr.port;
socket.close();
const b = await launch(port, await Deno.makeTempDir({ prefix: "card-pictures-" }));
const M = "globalThis.__muster";
const q = (selector: string) => `document.querySelector(${JSON.stringify(selector)})`;
const dialog = ".pm-lightbox", area = ".pm-zoomed", image = area + " img";
const assert = (ok: unknown, message: string) => { if (!ok) throw new Error(message); };

async function scrollTo(selector: string) {
  await b.eval(`${q(selector)}.scrollIntoView({block: 'center'})`);
}
async function fitted() {
  await b.wait(`(() => {
    const d = ${q(dialog)}, a = ${q(area)}, img = ${q(image)};
    if (!d || !a || !img?.complete || !img.width || !img.naturalWidth) return false;
    const r = d.getBoundingClientRect(), i = img.getBoundingClientRect(), box = a.getBoundingClientRect();
    return r.x === 0 && r.y === 0 && r.width === innerWidth && r.height === innerHeight &&
      i.left >= box.left - 1 && i.top >= box.top - 1 && i.right <= box.right + 1 && i.bottom <= box.bottom + 1 &&
      a.scrollHeight === a.clientHeight && a.scrollWidth === a.clientWidth &&
      !a.classList.contains("full-width") && d.contains(document.elementFromPoint(2, innerHeight / 2)) && d.getAttribute("aria-label") === img.alt &&
      ${q(".pm-cap")}.textContent === img.alt;
  })()`);
}
async function full() {
  await b.wait(`(() => {
    const a = ${q(area)}, img = ${q(image)};
    return a?.classList.contains("full-width") && a.scrollHeight > a.clientHeight &&
      a.scrollWidth === a.clientWidth && Math.abs(img.width - Math.min(img.naturalWidth, a.clientWidth)) <= 1;
  })()`);
}

async function checkScrollbarPixels() {
  // In the mock's wide order sheet these two spans are solid fills inside the picture,
  // underneath the two sidebar thumbs. The tall shots have bare backdrop at the page edge.
  const probes = [
    { file: "1440x900-wide", x: 233, reference: 237, spans: [[110, 135], [422, 437]] },
    ...[[1440, 900], [1100, 520]].flatMap(([w, h]) =>
      ["tall-fit", "tall-full-width"].map((mode) => ({
        file: `${w}x${h}-${mode}`, x: w - 4, reference: w - 12, spans: [[24, h - 24]],
      }))),
  ];
  const failures = [];
  for (const { file, x, reference, spans } of probes) {
    const png = await Deno.readFile(`${shots}/${file}.png`);
    const differences = await b.eval<number>(`(async () => {
      const img = new Image();
      img.src = "data:image/png;base64,${png.toBase64()}";
      await img.decode();
      if (img.width + "x" + img.height !== "${file.split("-")[0]}") throw new Error("Wrong screenshot size");
      const ctx = new OffscreenCanvas(img.width, img.height).getContext("2d");
      ctx.drawImage(img, 0, 0);
      const column = x => new Uint32Array(ctx.getImageData(x, 0, 1, img.height).data.buffer);
      const a = column(${x}), b = column(${reference});
      let differences = 0;
      for (const [start, end] of ${JSON.stringify(spans)}) {
        for (let y = start; y < end; y++) if (a[y] !== b[y]) differences++;
      }
      return differences;
    })()`);
    if (differences) failures.push(`${file}: ${differences} differing rows at x=${x}`);
  }
  assert(!failures.length, failures.join("\n"));
  console.log(`✓ ${probes.length} screenshot pixel checks: no sidebar or page thumb over the viewer`);
}

async function exerciseCards() {
  await b.goto(url);
  await b.wait(`${M}?.windowId.value != null`);
  assert((await b.eval(`${M}.rpc.call("hello", {})`)).version.includes("mock"), "Expected the mock daemon");
  await b.eval(`(async () => {
    const m = ${M}, w = await m.rpc.call("workspace.add", {path:"/tmp", name:"Bakery"});
    await m.rpc.call("channel.create", {workspace_id:w.id, name:"Bakery", agent:"shell", window_id:m.windowId.value});
  })()`);
  const seeded = await b.eval(`${M}.rpc.call("mock.matrix_seed", {})`);
  await b.goto("about:blank");
  await b.goto(url);
  await b.wait(q(".prs-tab"));
  for (const [width, height] of [[1440, 900], [1100, 520], ...(before ? [] : [[700, 800]])]) {
    const size = `${width}x${height}`;
    await b.size(width, height);
    const shot = (state: string) => width === 700 ? undefined : b.shot(`${shots}/${size}-${state}.png`);
    for (const layout of before ? ["question matrix"] : ["question strip", "question matrix"]) {
      const matrix = layout === "question matrix";
      await b.click(".questions-tab");
      await b.eval(`[...document.querySelectorAll('.qv-row')].find(el =>
        el.querySelector('.qv-qn').textContent === ${JSON.stringify(seeded.questions[matrix ? 0 : 1].number)}).click()`);
      const preview = matrix ? ".qv-card .mx-crop" : ".qv-card .qv-shot";
      const opener = matrix ? preview + " button" : preview;
      await b.wait(`${q(preview + " img")}?.naturalWidth === 1600`);
      if (matrix) assert(seeded.questions[0].pictures.every((p: { focus?: object }) => p.focus), "Both crops have focus points");
      await scrollTo(preview);
      if (matrix) await shot("closed");
      await b.click(preview);
      if (before) {
        assert(!await b.rect(".qv-lightbox"), "Original focused crop unexpectedly opened");
        await shot("wide");
        const tall = ".mx-pair > :last-child .mx-crop";
        await b.click(tall);
        assert(!await b.rect(".qv-lightbox"), "Original tall focused crop unexpectedly opened");
        await shot("tall-fit");
        await scrollTo(".mx-enlarge");
        await b.click(".mx-enlarge");
        await b.wait(q(".mx-crop.large"));
        await shot("tall-full-width");
        await b.click(".mx-enlarge");
        console.log(`✓ ${size} recorded both inert focused question crops and their Enlarge box`);
        continue;
      }
      await fitted();
      // Only the short 1100×520 window fits the wide shot below 80% of the area.
      assert(!!await b.rect(".picture-toggle") === (height === 520), `Unexpected Full width control for the wide shot at ${size}`);
      // Tab trapping alone cannot stop code in the covered toolbar/card from taking focus.
      assert(await b.eval(`(() => {
        const dialog = ${q(dialog)};
        for (const selector of [".qv-bar button", ".qv-body .qv-row"]) {
          document.querySelector(selector).focus({ preventScroll: true });
          if (!dialog.contains(document.activeElement)) return false;
        }
        return true;
      })()`), "The covered question toolbar and card cannot take focus");
      if (matrix) await shot("wide");
      const wideCaption = await b.eval(`${q(image)}.alt`);
      await b.click(image);
      assert(await b.eval(q(dialog) + " !== null"), "Clicking the wide picture closed it");
      await b.key("Right");
      await fitted();
      assert(await b.eval(`${q(image)}.naturalHeight === 2500 && ${q(image)}.alt !== ${JSON.stringify(wideCaption)}`), "Next caption and tall capture");
      assert(await b.rect(".picture-toggle"), "Tall picture offers Full width");
      if (matrix) await shot("tall-fit");
      if (width === 1440 && !matrix) {
        const initial = (await b.rect(image))!;
        await b.size(1100, 520);
        await fitted();
        assert((await b.rect(image))!.h < initial.h, "Open picture refits on resize");
        await b.size(width, height);
        await fitted();
      }
      await b.click(image);
      await full();
      if (matrix) await shot("tall-full-width");
      const r = (await b.rect(area))!;
      await b.clickAt(r.x + r.w / 2, r.y + r.h / 2);
      await fitted();
      await b.eval(`${q(".qv-lightbox-close")}.focus()`);
      await b.key("Shift+Tab");
      await b.wait(`document.activeElement === ${q(".picture-toggle")}`);
      await b.key("Enter");
      await full();
      await b.key("Left");
      await fitted();
      assert(await b.eval(`${q(image)}.alt === ${JSON.stringify(wideCaption)}`), "Previous wraps back to wide");
      await b.wait(`${q(dialog)}.contains(document.activeElement)`);
      if (width === 1440) {
        assert(await b.eval(`document.activeElement === ${q(".qv-lightbox-close")}`), "Left from Fit keeps the keyboard on Close");
        if (!matrix) {
          await b.size(1100, 520);
          await b.wait(q(".picture-toggle"));
          await b.click(".picture-toggle");
          await full();
          await b.eval(`${q(area)}.focus()`);
          await b.size(width, height);
          await fitted();
          await b.wait(`document.activeElement === ${q(".qv-lightbox-close")}`);
          console.log("✓ resizing away the focused full-width scroller keeps the keyboard on Close");
        }
      }
      const focused = await b.eval("document.activeElement.textContent");
      await b.key("Tab");
      await b.key("Shift+Tab");
      assert(await b.eval(`${q(dialog)}.contains(document.activeElement) && document.activeElement.textContent === ${JSON.stringify(focused)}`), "Tab stays inside the dialog");
      await b.key("Escape");
      await b.wait(`!${q(dialog)} && document.activeElement === ${q(opener)}`);
      if (matrix) {
        await scrollTo(".mx-enlarge");
        await b.click(".mx-enlarge");
        await b.wait(q(".mx-crop.large"));
        await scrollTo(preview);
      }
      await b.click(preview);
      await fitted();
      await b.clickAt(2, Math.floor(height / 2));
      await b.wait(`!${q(dialog)} && document.activeElement === ${q(opener)}`);
      console.log(`✓ ${size} ${layout}: window coverage, fit, full width, navigation, dismissal and focus`);
    }
    await b.click(".prs-tab");
    await b.eval(`${q("#prs-pill-" + seeded.prs[1].id)}.click()`);
    const prShot = ".pb-stage .pm-shot";
    await b.wait(`${q(prShot + " img")}?.naturalWidth === 1600`);
    await scrollTo(prShot);
    await b.click(prShot);
    await b.wait(`${q(image)}?.naturalWidth === 1600`);
    // Measured on the untouched build at 70faba6, with the same cards, sidebar and window sizes.
    const expected = width === 1440 ? [24, 70.578125, 1392, 730]
      : width === 1100 ? [24, 70.578125, 1052, 350] : [24, 70.578125, 652, 630];
    const rect = (await b.rect(area))!;
    assert([rect.x, rect.y, rect.w, rect.h].every((v, i) => Math.abs(v - expected[i]) < 0.1),
      `PR picture area differs from baseline: ${JSON.stringify(rect)}`);
    await shot("pr-open");
    for (const side of ["before", "after"]) {
      if (side === "after") await b.click(".pm-seg button:last-child");
      await b.wait(`${q(image)}?.complete && ${q(".pm-seg button.on")}.textContent.toLowerCase() === "${side}"`);
      const fit = await b.rect(image);
      await b.click(image);
      assert(await b.eval(`${q(area)} && !${q(area)}.classList.contains("full-width") &&
        getComputedStyle(${q(image)}).cursor !== "zoom-in" && !${q(".picture-toggle")}`) &&
        JSON.stringify(await b.rect(image)) === JSON.stringify(fit), "Clicking either PR picture keeps it fitted");
    }
    await b.eval(`${q(".qv-lightbox-close")}.focus()`);
    await b.key("Escape");
    await b.wait(`!${q(dialog)}`);
    console.log(`✓ ${size} PR picture area, Before/After and fitted clicks match the untouched build`);
  }
  // The saved pre-viewer build never opens a focused PR crop.
  if (!before) await checkPrCrops(seeded.prs[0].id);
  if (!before) {
    const pending = await checkQuestionUpdates(seeded.questions[0].id, seeded.questions[1].id);
    await checkPaneSwitch(pending);
  }
  assert(!b.console.some((s) => /^(error|exception)/i.test(s)), b.console.join("\n"));
}

async function checkPrCrops(id: number) {
  await b.size(1440, 900);
  await b.click(`#prs-pill-${id}`);
  await b.wait(`${q(".mx-crop img")}?.naturalWidth > 0`);
  for (const large of [false, true]) {
    if (large) {
      await scrollTo(".mx-enlarge");
      await b.click(".mx-enlarge");
      await b.wait(q(".mx-crop.large"));
    }
    for (const crop of [".mx-crop", ".mx-table td:last-child .mx-crop"]) {
      await scrollTo(crop);
      assert(await b.rect(crop + " button"), `A focused PR crop has no viewer button (Enlarge ${large ? "on" : "off"})`);
      await b.click(crop);
      // The PR viewer labels the dialog "Before: <caption>"; the question viewer's fitted() check doesn't apply.
      await b.wait(`(() => {
        const d = ${q(dialog)}, a = ${q(area)}, img = ${q(image)}, alt = ${q(crop + " img")}.alt;
        if (!d || !img?.complete || !img.naturalWidth) return false;
        const r = d.getBoundingClientRect();
        return r.x === 0 && r.y === 0 && r.width === innerWidth && r.height === innerHeight &&
          a.scrollHeight === a.clientHeight && a.scrollWidth === a.clientWidth &&
          img.alt === alt && d.getAttribute("aria-label").endsWith(alt);
      })()`);
      await b.key("Escape");
      await b.wait(`!${q(dialog)}`);
    }
  }
  console.log("✓ focused PR crops open the fitted viewer before and after Enlarge");
}

async function checkPaneSwitch(number: string) {
  await b.click(".questions-tab");
  await b.key("Alt+d");
  await b.wait(`${q(".pane.focused .xterm")} && ${q(".questions-view")}`);
  await b.key("Alt+Left");
  await b.wait(q(".pane.focused .questions-view"));
  await b.eval(`[...document.querySelectorAll('.qv-row')].find(el =>
    el.querySelector('.qv-qn').textContent === ${JSON.stringify(number)}).click()`);
  await scrollTo(".qv-card .qv-shot");
  await b.click(".qv-card .qv-shot");
  await fitted();
  await b.key("Alt+Right");
  await b.wait(`!${q(dialog)} && ${q(".pane.focused .xterm")}`);
  await b.key("Alt+z");
  await b.wait(`${q(".pane.zoomed .xterm")} && !${q(".questions-view")}.getClientRects().length`);
  for (const selector of [".channels-scroll", ".ap-feed-list"]) {
    assert(await b.eval(`${q(selector)}.getClientRects().length && getComputedStyle(${q(selector)}).visibility === "visible"`),
      selector + " stays visible while the terminal is zoomed");
  }
  await b.key("Alt+z");
  console.log("✓ Alt+Right then Alt+Z closes the question viewer and keeps both sidebar lists visible");
}

async function checkQuestionUpdates(matrixId: number, stripId: number) {
  // Start with the strip as the automatic first card, without ever picking its row.
  await b.eval(`${M}.rpc.call("mock.question_record", {id:${matrixId}, pick:["a"]})`);
  await b.goto("about:blank");
  await b.goto(url);
  await b.wait(q(".questions-tab"));
  await b.click(".questions-tab");
  await b.wait(`${q(".qv-row.sel .qv-qn")}?.textContent === "Q${stripId}"`);
  await scrollTo(".qv-shot");
  await b.click(".qv-shot");
  await fitted();
  const caption = await b.eval(`${q(image)}.alt`);
  const first = await b.eval<{ number: string }>(`${M}.rpc.call("mock.question_post", {question:"Which tray ships first?",
    holding_up:"Packing the orders", asker_session:1, picture:"Tray order"})`);
  await b.wait(`${q(".qv-row .qv-qn")}.textContent === ${JSON.stringify(first.number)}`);
  assert(await b.eval(`${q(image)}?.alt === ${JSON.stringify(caption)} && ${q(".qv-row.sel .qv-qn")}.textContent === "Q${stripId}"`),
    "The new holding-up question leaves the displayed picture and card pinned");
  await b.eval(`${M}.rpc.call("mock.question_record", {id:${stripId}, pick:["a"]})`);
  await b.wait(`!${q(dialog)} && ${q(".qv-row.sel .qv-qn")}.textContent === ${JSON.stringify(first.number)} &&
    document.activeElement === ${q(".qv-q")}`);
  console.log("✓ newly posted work keeps the automatic card pinned, and an external answer moves focus to the next card");
  return first.number;
}

try {
  if (flag !== "--pixels-only") await exerciseCards();
  if (!before) await checkScrollbarPixels();
} finally {
  await b.close();
}
