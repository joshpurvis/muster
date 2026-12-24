import { useState } from "preact/hooks";
import {
  activeChannelId, changeFolders, channelFolders, channels, folderGone, foldersMade, sessionsByChannel, toast, unread,
  windowChannels, windowFolders, windowId,
} from "../state.ts";
import {
  addFolder, changeFolder, type ChannelDrop, type ChannelFolder, channelOrder, fileChannel, folderOf, newFolderId, nowMade,
  placeFolder, removeFolder,
} from "../layout/channelFolders.ts";
import { channelActivity } from "../sidebar.ts";
import { IconChevron, IconFolder, IconMore } from "../icons.tsx";
import { cx } from "../util.ts";
import { rpc } from "../rpc.ts";
import { InlineEdit } from "./common.tsx";
import { closeCard } from "./AgentCard.tsx";
import { contextMenu, openMenuAt, type MenuItem } from "./Menu.tsx";

const current = () => channelFolders.peek();

export function NewFolder({ done }: { done: () => void }) {
  return <div class="channel-rename"><InlineEdit fields={[{ value: "", label: "Folder name" }]}
    onCancel={done} onCommit={([name]) => {
      const id = newFolderId();
      foldersMade.value = nowMade(foldersMade.peek(), windowId.peek(), id);
      changeFolders(addFolder(id, name));
      done();
      requestAnimationFrame(() => document.querySelector<HTMLButtonElement>(`[data-folder="${id}"] button`)?.focus());
    }} /></div>;
}

export function FolderHeader({ folder, ids }: { folder: ChannelFolder; ids: number[] }) {
  const [editing, edit] = useState(false);
  const { id, name, collapsed } = folder;
  const change = (patch: { name?: string; collapsed?: boolean }) => changeFolders(changeFolder(id, patch));
  // Past the next folder shown here: those between belong to other windows.
  const beside = (delta: number) => {
    const shown = windowFolders.peek();
    return shown[shown.findIndex((f) => f.id === id) + delta];
  };
  const shift = (delta: number) => {
    const next = beside(delta);
    if (next) changeFolders(placeFolder(id, next.id, delta > 0));
  };
  const items = (): MenuItem[] => [
    { label: "Rename folder", run: () => edit(true) },
    { label: "Move up", disabled: !beside(-1), run: () => shift(-1) },
    { label: "Move down", disabled: !beside(1), run: () => shift(1) },
    "sep",
    { label: "Remove folder", hint: "Keep channels", run: () => changeFolders(removeFolder(id)) },
  ];
  if (editing) return <div class="channel-rename"><InlineEdit fields={[{ value: name, label: "Folder name" }]}
    onCommit={([name]) => { change({ name }); edit(false); }} onCancel={() => edit(false)} /></div>;
  const activity = channelActivity(ids.flatMap((id) => sessionsByChannel.value.get(id) ?? []));
  const active = collapsed && ids.some((ch) => ch === activeChannelId.value);
  const fresh = collapsed && ids.some((ch) => unread.value.has(ch));
  return <div class={cx("folder-head", active && "active", fresh && "unread")} data-folder={id} {...contextMenu(items)}>
    <button type="button" class="folder-toggle" aria-expanded={!collapsed}
      data-tip={`${name} · ${ids.length} ${ids.length === 1 ? "channel" : "channels"} · Drop a channel here`}
      onClick={() => { closeCard(); change({ collapsed: !collapsed }); }}
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        change({ collapsed: e.key === "ArrowLeft" });
      }}>
      <IconChevron size={11} class={collapsed ? "" : "open"} /><IconFolder size={13} />
      <span class="channel-name">{name}</span>
      {collapsed && (activity.attention || activity.working || activity.state === "starting")
        ? <span class={cx("row-state", activity.attention ? "attention" : "busy")}>{activity.label}</span>
        : <span class="channel-count">{ids.length}</span>}
    </button>
    <button type="button" class="ap-icon-btn channel-more" aria-label={`Folder menu for ${name}`} aria-haspopup="menu"
      onClick={(e) => openMenuAt(e.currentTarget, items(), { alignRight: false })}><IconMore size={12} /></button>
  </div>;
}

function siblings(folder: number) {
  const folders = current();
  return windowChannels.peek().map((c) => c.id).filter((id) => folderOf(folders, id) === folder);
}

let moving = false;
export async function moveChannel(id: number, drop: ChannelDrop) {
  if (moving || !windowChannels.peek().some((c) => c.id === id)) return;
  const win = windowId.peek();
  // Another window can remove it while this one's menu is open, or while the order is saved below.
  const gone = () => drop.folder !== 0 && !current().some((f) => f.id === drop.folder);
  if (gone()) return folderGone();
  const group = siblings(drop.folder);
  if (drop.anchor != null && (!group.includes(drop.anchor) || drop.anchor === id)) return;
  const all = [...channels.peek()].sort((a, b) => a.sort_order - b.sort_order || a.id - b.id).map((c) => c.id);
  const ids = channelOrder(all, group, id, drop);
  closeCard();
  moving = true;
  try {
    if (ids.some((v, i) => v !== all[i])) {
      await rpc.call("channel.reorder", { ids });
      const order = new Map(ids.map((x, i) => [x, i]));
      channels.value = channels.peek().map((c) => ({ ...c, sort_order: order.get(c.id) ?? c.sort_order }));
    }
    if (win !== windowId.peek()) return;
    if (gone()) return folderGone();
    if (folderOf(current(), id) !== drop.folder || current().some((f) => f.id === drop.folder && f.collapsed)) {
      changeFolders((folders) => fileChannel(folders, id, drop.folder));
    }
    requestAnimationFrame(() => document.querySelector(`.channel-row[data-channel-id="${id}"]`)?.scrollIntoView({ block: "nearest" }));
  } catch (e) {
    toast("error", `Couldn't move channel: ${e instanceof Error ? e.message : e}`);
  } finally {
    moving = false;
  }
}

export function moveItems(id: number): MenuItem[] {
  const folders = current();
  const folder = folderOf(folders, id);
  const group = siblings(folder);
  const i = group.indexOf(id);
  const step = (delta: number) => ({
    label: delta < 0 ? "Move up" : "Move down", disabled: !group[i + delta],
    run: () => moveChannel(id, { folder, anchor: group[i + delta], after: delta > 0 }),
  });
  return [step(-1), step(1), ...(folders.length ? [{
    label: "Move to folder",
    submenu: [...folders, { id: 0, name: "Unfiled" }].map((f) => ({
      label: f.name, checked: f.id === folder, disabled: f.id === folder,
      run: () => moveChannel(id, { folder: f.id }),
    })),
  }] : [])];
}
