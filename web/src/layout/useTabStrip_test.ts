import { h, render } from "preact";
import type { TabOrder } from "./tab_slots.ts";
import { useTabStrip } from "./useTabStrip.ts";

function assert(value: unknown, message: string) { if (!value) throw new Error(message); }

// Only the DOM that Preact and useTabStrip touch, with 100px tabs in a 300px strip. Real
// Preact renders into it, so refs, cleanups and listeners behave as they do in the app:
// after an unmount the detached element keeps its listeners, but its ref is null.
class El {
  children: El[] = [];
  parentNode: El | null = null;
  className = "";
  scrollLeft = 0;
  clientWidth = 300;
  onscroll = null;
  onwheel = null;
  style = { width: "", paddingLeft: "", flex: "", setProperty() {}, removeProperty() {} };
  #listeners = new Map<string, (e: object) => void>();
  get childNodes() { return this.children; }
  get childElementCount() { return this.children.length; }
  get firstChild() { return this.children[0] ?? null; }
  get nextSibling() { return this.parentNode?.children[this.parentNode.children.indexOf(this) + 1] ?? null; }
  get parentElement() { return this.parentNode; }
  get scrollWidth() { return this.children.length * 100; }
  insertBefore(el: El, before: El | null) {
    el.parentNode?.removeChild(el);
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, el);
    el.parentNode = this;
    return el;
  }
  removeChild(el: El) {
    this.children.splice(this.children.indexOf(el), 1);
    el.parentNode = null;
  }
  setAttribute() {}
  removeAttribute() {}
  addEventListener(type: string, listener: (e: object) => void) { this.#listeners.set(type, listener); }
  dispatch(type: string, init = {}) { this.#listeners.get(type)!.call(this, { type, preventDefault() {}, ...init }); }
  matches() { return false; }
  querySelector(selector: string) {
    return selector === ".tab.active" ? this.children.find((t) => t.className === "tab active") ?? null : null;
  }
  querySelectorAll() { return this.children; }
  getBoundingClientRect() {
    const tab = this.className.startsWith("tab ");
    const left = tab ? this.parentNode!.children.indexOf(this) * 100 - this.parentNode!.scrollLeft : 0;
    const width = tab ? 100 : this.clientWidth;
    return { left, width, right: left + width };
  }
}

const timers = new Set<number>();
const { setTimeout: start, clearTimeout: stop } = globalThis;
Object.assign(globalThis, {
  document: { createElementNS: () => new El() },
  ResizeObserver: class { observe() {} disconnect() {} },
  setTimeout: (run: () => void, ms: number) => {
    const id = start(run, ms);
    timers.add(id);
    return id;
  },
  clearTimeout: (id?: number) => {
    timers.delete(id!);
    stop(id);
  },
});

function Strip({ tabs, active }: TabOrder) {
  const { tabsRef, onWheel, onScroll } = useTabStrip({ tabs, active }, false);
  return h("div", { className: "tabstrip" },
    h("div", { className: "tabs", ref: tabsRef, onWheel, onScroll },
      tabs.map((id) => h("div", { key: id, className: id === active ? "tab active" : "tab idle" }))));
}

/** A strip scrolled to its last tab, just after an earlier tab closed: the slots are held. */
function held() {
  const root = new El();
  const show = (order: TabOrder | null) => render(order && h(Strip, order), root as unknown as Element);
  show({ tabs: [1, 2, 3, 4, 5], active: 5 });
  const tabs = root.children[0].children[0];
  tabs.scrollLeft = 200;
  show({ tabs: [1, 3, 4, 5], active: 5 });
  assert(tabs.style.width === "300px" && timers.size === 1, "closing a tab holds the slots");
  assert(tabs.scrollLeft === 100, "the hold moves scrollLeft, so the browser queues a scroll event");
  return { root, tabs, unmount: () => show(null) };
}

Deno.test("a strip unmounted while its slots are held ignores late scroll and wheel events", () => {
  const { root, tabs, unmount } = held();
  unmount();
  assert(!root.children.length, "the strip is detached");
  assert(timers.size === 0, "no settle timer survives the unmount");
  tabs.dispatch("scroll");
  tabs.dispatch("wheel", { deltaX: 0, deltaY: 40 });
  assert(tabs.scrollLeft === 100, "a detached strip does not scroll");
});

Deno.test("a mounted strip keeps the hold for its own scroll and releases it for the user's", () => {
  const byScroll = held();
  byScroll.tabs.dispatch("scroll");
  assert(byScroll.tabs.style.width === "300px", "the queued scroll event keeps the hold");
  byScroll.tabs.scrollLeft = 60;
  byScroll.tabs.dispatch("scroll");
  assert(byScroll.tabs.style.width === "" && timers.size === 0, "a user scroll releases it");
  byScroll.unmount();

  const byWheel = held();
  byWheel.tabs.dispatch("wheel", { deltaX: 0, deltaY: -40 });
  assert(byWheel.tabs.style.width === "" && timers.size === 0, "a wheel releases it");
  assert(byWheel.tabs.scrollLeft === 60, "a vertical wheel scrolls sideways");
  byWheel.unmount();
});
