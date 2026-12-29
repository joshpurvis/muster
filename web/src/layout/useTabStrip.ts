import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { closeOffset, slotEdges, type TabOrder } from "./tab_slots.ts";

function reveal(el: HTMLElement) {
  const tab = el.querySelector(".tab.active");
  if (!tab) return;
  const r = tab.getBoundingClientRect();
  const box = el.getBoundingClientRect();
  if (r.left < box.left) el.scrollLeft -= box.left - r.left + 8;
  else if (r.right > box.right) el.scrollLeft += r.right - box.right + 8;
}

// Read the outgoing DOM only on removal, before Preact removes the tab and the
// browser clamps scrollLeft. Use actual slots including flex shrink and badges.
function snapshot(el: HTMLElement, offset: number, count: number) {
  const box = el.getBoundingClientRect();
  const active = el.querySelector(".tab.active")?.getBoundingClientRect();
  // If the user scrolled away, let normal reveal bring the successor into view.
  if (
    !active || active.right <= box.left || active.left >= box.right || el.querySelector(".confirm, .renaming")
  ) return;
  const slots = Array.from(el.children).slice(offset, offset + count).map((t) => t.getBoundingClientRect());
  if (slots.length !== count) return;
  const edges = slotEdges(slots[0].left - box.left, slots[count - 1].right - box.left, box.width);
  return { ...edges, width: box.width, slots };
}

export function useTabStrip(order: TabOrder, dragging: boolean) {
  const tabsRef = useRef<HTMLDivElement>(null);
  const [overflow, setOverflow] = useState(false);
  const previous = useRef<TabOrder | null>(null);
  const held = useRef<{ scroll: number; timer: number } | null>(null);

  const measure = () => {
    const el = tabsRef.current;
    if (el) setOverflow(el.scrollWidth > el.clientWidth + 1 && el.childElementCount > 1);
  };

  function settle(showActive = true) {
    const el = tabsRef.current;
    if (!el || !held.current) return;
    clearTimeout(held.current.timer);
    held.current = null;
    el.style.width = el.style.paddingLeft = "";
    el.style.removeProperty("--tab-tail");
    for (const tab of el.querySelectorAll<HTMLElement>(".tab")) tab.style.flex = "";
    measure();
    if (showActive) reveal(el);
  }

  const old = previous.current;
  const changed = held.current && old &&
    (old.active !== order.active || old.tabs.length !== order.tabs.length ||
      old.tabs.some((id, i) => id !== order.tabs[i]));
  const offset = old && !dragging ? closeOffset(old, order) : null;
  const saved = offset !== null && tabsRef.current && snapshot(tabsRef.current, offset, order.tabs.length);

  useLayoutEffect(() => {
    // A drop into another pane also removes a tab from this one.
    previous.current = dragging ? null : order;
    const el = tabsRef.current;
    if (!el) return;
    if (saved) {
      el.style.width = saved.width + "px";
      el.style.paddingLeft = saved.leading + "px";
      el.style.setProperty("--tab-tail", saved.trailing + "px");
      saved.slots.forEach((r, i) => {
        const tab = el.children[i] as HTMLElement | undefined;
        if (tab) tab.style.flex = `0 0 ${r.width}px`;
      });
      el.scrollLeft = saved.scroll;
      clearTimeout(held.current?.timer);
      // Keep the close button under a stationary pointer. Alt+W with the
      // pointer elsewhere has no pointerleave, so settle after a pause.
      const timer = el.parentElement?.matches(":hover") ? 0 : setTimeout(() => settle(), 1000);
      held.current = { scroll: el.scrollLeft, timer };
    } else if (changed || dragging || (held.current && el.querySelector(".confirm, .renaming"))) {
      settle();
    }
    measure();
  });

  useLayoutEffect(() => {
    const el = tabsRef.current;
    const strip = el?.parentElement;
    if (!el || !strip) return;
    let width = strip.clientWidth;
    const ro = new ResizeObserver(() => {
      if (width !== strip.clientWidth) settle();
      width = strip.clientWidth;
      measure();
    });
    ro.observe(strip);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Holding the slots can move scrollLeft, which queues a scroll event for the next
  // frame. If the strip unmounts first (a channel switch), the browser still sends
  // that event to the detached element, so drop the hold along with its timer.
  useLayoutEffect(() => () => {
    clearTimeout(held.current?.timer);
    held.current = null;
  }, []);

  useLayoutEffect(() => {
    if (!held.current && tabsRef.current) reveal(tabsRef.current);
  }, [order.active, order.tabs.length, overflow]);

  const onWheel = (e: WheelEvent) => {
    settle(false);
    const el = tabsRef.current;
    if (!el || el.scrollWidth <= el.clientWidth) return;
    // Vertical wheels scroll the strip sideways.
    if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      e.preventDefault();
      el.scrollLeft += e.deltaY;
    }
  };
  const onScroll = () => {
    const el = tabsRef.current;
    if (el && held.current && el.scrollLeft !== held.current.scroll) settle(false);
  };
  return { tabsRef, overflow, onWheel, onScroll, onPointerLeave: () => settle() };
}
