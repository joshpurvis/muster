// From web/ with a built UI and a separate MOCK_PORT=18762 deno task mock:
// deno run --allow-net=127.0.0.1 --allow-run=chromium dev/e2e_tab_close.ts 18762 19368
import { launch } from "./cdp.ts";

const [port, cdp] = Deno.args.map(Number);
const dir = Deno.cwd() + "/../.muster-shots";
const b = await launch(cdp, dir + "/tab-close-browser");
const rpc = (method: string, params = {}) =>
  b.eval(`__muster.rpc.call("${method}",${JSON.stringify(params)})`);
const moveAway = () => b.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 500, y: 400 });
const count = (n: number) => b.wait(`document.querySelectorAll(".tabs .tab").length === ${n}`);
const read = () =>
  b.eval(`(() => {
  const el = document.querySelector(".tabs"), active = el.querySelector(".active");
  const box = el.getBoundingClientRect(), r = active.getBoundingClientRect();
  return { id:active.dataset.tabSid, index:[...el.children].indexOf(active), x:r.x, width:r.width,
    close:active.querySelector(".tab-close").getBoundingClientRect().x,
    visible:r.left >= box.left - 1 && r.right <= box.right + 1,
    scroll:el.scrollLeft, max:el.scrollWidth - el.clientWidth,
    more:!!document.querySelector(".tab-more"), badge:!!active.querySelector(".tab-perm") };
})()`);

function check(ok: boolean, message: string) {
  if (!ok) throw new Error(message);
}

const cases = [
  // name, count, selected index, number of closes
  ["overflow", 15, 11, 3],
  ["last", 12, 11, 7], // cross from scrolling to fitting without moving the pointer
  ["flex", 6, 2, 3],
  ["badge", 5, 1, 3],
  ["inactive", 6, 3, 3],
  ["wheel", 15, 11, 2],
  ["switch", 15, 11, 2],
  ["drag", 6, 2, 1],
  ["add", 6, 2, 2],
  ["resize", 6, 2, 1],
] as const;

try {
  await b.size(1660, 800);
  await b.goto(`http://127.0.0.1:${port}/#token=dev`);
  await b.wait("!!globalThis.__muster");
  if (!String((await rpc("hello")).version).includes("mock")) throw new Error("Mock only");
  const workspace = await rpc("workspace.add", { path: dir });
  for (const [name, n, at, closes] of cases) {
    const c = await rpc("channel.create", {
      workspace_id: workspace.id,
      name,
      permissions: { claude_mode: name === "badge" ? "auto" : "default" },
    });
    try {
      for (let i = 0; i < n; i++) {
        await rpc("session.spawn", {
          channel_id: c.id,
          kind: "shell",
          name: name === "badge" && i % 2 ? "short" : "Development terminal " + i,
        });
      }
      const sel = `[data-channel-id="${c.id}"] .channel-select`;
      await b.wait(`!!document.querySelector('${sel}')`);
      await b.click(sel);
      await count(n);
      await b.wait(
        `[...__muster.sessions.value.values()].filter(s => s.channel_id === ${c.id}).every(s => s.state === "idle")`,
      );
      await b.eval('document.querySelector(".tabs").scrollLeft = 10000');
      await b.click(`.tabs .tab:nth-child(${at + 1}) .tab-icon`);
      await moveAway();
      const before = await read();
      check(before.index === at && before.visible && before.scroll === before.max, name + " setup");
      check(before.more === (n > 6) && before.badge === (name === "badge"), name + " controls");
      if (name === "flex") check(before.width > 96 && before.width < 220, "expected flex shrink");

      const button = (await b.rect(".tabs .active .tab-close"))!;
      for (let i = 1; i <= closes; i++) {
        if (name === "flex" || name === "switch" || (name === "last" && i % 2 === 0)) await b.key("Alt+w");
        else if (name === "inactive") {
          await b.click(i === 2 ? ".tabs .tab:last-child" : ".tabs .tab:first-child", { button: "middle" });
        } else {
          // Do not relocate the pointer to follow a moving button.
          await b.clickAt(button.x + button.w / 2, button.y + button.h / 2);
        }
        await count(n - i);
        const now = await read();
        check(
          Math.abs(now.x - before.x) < 1 && Math.abs(now.close - before.close) < 1,
          `${name} close ${i}: ${JSON.stringify({ before, now })}`,
        );
        check(now.more === (now.max > 1), name + " overflow");
        if (name === "inactive") check(now.id === before.id, "inactive close switched selection");
        else check(now.index === Math.min(at, n - i - 1), name + " successor");
      }

      if (name === "wheel") {
        await b.send("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: button.x,
          y: button.y,
          deltaY: -180,
          deltaX: 0,
        });
        await b.wait(`document.querySelector(".tabs").scrollLeft < ${before.max - 200}`);
        const now = await read();
        check(now.max < before.max && now.scroll < now.max, "wheel did not release and scroll");
      } else if (name === "switch") {
        await b.key("Alt+1");
        const now = await read();
        check(now.index === 0 && now.visible && now.max < before.max, "keyboard reveal");
        await b.eval('document.querySelector(".tabs .active").focus()');
        await b.key("End");
        const last = await read();
        check(last.index === n - closes - 1 && last.visible, "roving focus to last tab");
      } else if (name === "drag") {
        const tab = (await b.rect(".tabs .active"))!;
        const first = (await b.rect(".tabs .tab"))!;
        await b.drag([tab.x + 20, tab.y + 12], [first.x + 10, first.y + 12]);
        const now = await read();
        check(now.index === 0 && now.width > before.width, "drag to first slot");
      } else if (name === "add") {
        await b.key("Alt+t");
        await count(n - closes + 1);
        const now = await read();
        // The new shell may have a shorter label. Check expansion on an original tab.
        const first = (await b.rect(".tabs .tab"))!;
        check(now.index === at + 1 && first.w > before.width && now.visible, "add tab " + JSON.stringify(now));
      } else if (name === "resize") {
        await b.size(1800, 800);
        await b.wait(
          `document.querySelector(".tabs .active").getBoundingClientRect().width > ${before.width + 1}`,
        );
      } else {
        if (name !== "flex") await moveAway();
        await b.wait(
          `Math.abs(document.querySelector(".tabs .active").getBoundingClientRect().x - ${before.x}) > 1`,
        );
        const now = await read();
        check(now.visible && now.max === now.scroll && now.more === (name === "overflow"), name + " settle");
      }
      console.log("PASS", name, closes, "closes at", before.x);
    } finally {
      await rpc("channel.archive", { id: c.id });
    }
  }
} finally {
  await b.close();
}
