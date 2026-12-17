import { moveChannel } from "./ChannelFolders.tsx";
import { closeCard } from "./AgentCard.tsx";
import type { ChannelDrop } from "../layout/channelFolders.ts";

/** A click still selects the channel. After five pixels the row owns the gesture,
 * including its trailing click, so dragging a stopped agent never starts it. */
export function channelDrag(e: PointerEvent, id: number, start: () => void) {
  if (e.button !== 0 || !e.isPrimary || (e.target as Element).closest(".row-chip")) return;
  const button = e.currentTarget as HTMLElement;
  const scroll = button.closest<HTMLElement>(".channels-scroll")!;
  const row = button.closest<HTMLElement>(".channel-row")!;
  let dragging = false;
  let marker: HTMLElement | null = null;
  let frame = 0;
  let x = e.clientX, y = e.clientY;
  function target(): ChannelDrop | null {
    marker?.removeAttribute("data-drop");
    marker = document.elementFromPoint(x, y)?.closest<HTMLElement>(".channel-row[data-channel-id], [data-folder]") ?? null;
    if (!marker || !scroll.contains(marker) || marker === row) return null;
    const anchor = Number(marker.dataset.channelId);
    if (!anchor) {
      marker.dataset.drop = "inside";
      return { folder: Number(marker.dataset.folder) };
    }
    const r = marker.getBoundingClientRect();
    const after = y >= r.top + r.height / 2;
    marker.dataset.drop = after ? "after" : "before";
    return { folder: Number(marker.dataset.group), anchor, after };
  }
  function tick() {
    frame = 0;
    if (!button.isConnected) return cancel();
    const r = scroll.getBoundingClientRect();
    if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) {
      const step = y < r.top + 22 ? -7 : y > r.bottom - 22 ? 7 : 0;
      if (step) {
        scroll.scrollTop += step;
        frame = requestAnimationFrame(tick);
      }
    }
    target();
  }
  function move(ev: PointerEvent) {
    if (ev.pointerId !== e.pointerId) return;
    x = ev.clientX;
    y = ev.clientY;
    if (!dragging) {
      if (Math.hypot(x - e.clientX, y - e.clientY) < 5) return;
      dragging = true;
      start();
      closeCard();
      button.setPointerCapture(e.pointerId);
      document.body.classList.add("dragging");
      row.classList.add("moving-channel");
    }
    if (!frame) frame = requestAnimationFrame(tick);
  }
  function cancel() {
    cancelAnimationFrame(frame);
    marker?.removeAttribute("data-drop");
    if (dragging) {
      row.classList.remove("moving-channel");
      document.body.classList.remove("dragging");
    }
    removeEventListener("pointermove", move, true);
    removeEventListener("pointerup", up, true);
    removeEventListener("pointercancel", cancel, true);
    removeEventListener("keydown", key, true);
    removeEventListener("blur", cancel);
  }
  function up(ev: PointerEvent) {
    if (ev.pointerId !== e.pointerId) return;
    x = ev.clientX;
    y = ev.clientY;
    const drop = dragging && target();
    cancel();
    if (drop) moveChannel(id, drop);
  }
  function key(ev: KeyboardEvent) {
    if (ev.key !== "Escape") return;
    ev.preventDefault();
    ev.stopPropagation();
    cancel();
  }
  addEventListener("pointermove", move, true);
  addEventListener("pointerup", up, true);
  addEventListener("pointercancel", cancel, true);
  addEventListener("keydown", key, true);
  addEventListener("blur", cancel);
}
