import { useState } from "preact/hooks";
import {
  activeChannelId, channelLayout, channels, sessionsByChannel, toast, unread, updateSidebar, windowChannels, windowId,
} from "../state.ts";
import { channelOrder, fileChannel, folderOf, type ChannelDrop, type ChannelFolder } from "../layout/channelFolders.ts";
import { channelActivity } from "../sidebar.ts";
import { IconChevron, IconFolder, IconMore } from "../icons.tsx";
import { cx } from "../util.ts";
import { rpc } from "../rpc.ts";
import { InlineEdit } from "./common.tsx";
import { closeCard } from "./AgentCard.tsx";
import { contextMenu, openMenuAt, type MenuItem } from "./Menu.tsx";

const current = () => channelLayout.peek()?.sidebar.folders ?? [];
const save = (folders: ChannelFolder[]) => updateSidebar({ folders });

export function NewFolder({ done }: { done: () => void }) {
  return <div class="channel-rename"><InlineEdit fields={[{ value: "", label: "Folder name" }]}
    onCancel={done} onCommit={([name]) => {
      const folders = current();
      const id = Math.max(0, ...folders.map((f) => f.id)) + 1;
      save([{ id, name, collapsed: false, members: [] }, ...folders]);
      done();
      requestAnimationFrame(() => document.querySelector<HTMLButtonElement>(`[data-folder="${id}"] button`)?.focus());
    }} /></div>;
}

export function FolderHeader({ folder, ids }: { folder: ChannelFolder; ids: number[] }) {
  const [editing, edit] = useState(false);
  const { id, name, collapsed } = folder;
  const change = (patch: Partial<ChannelFolder>) => save(current().map((f) => f.id === id ? { ...f, ...patch } : f));
  const shift = (delta: number) => {
    const folders = [...current()];
    const i = folders.findIndex((f) => f.id === id);
    if (i < 0 || !folders[i + delta]) return;
    folders.splice(i + delta, 0, ...folders.splice(i, 1));
    save(folders);
  };
  const items = (): MenuItem[] => [
    { label: "Rename folder", run: () => edit(true) },
    { label: "Move up", disabled: current()[0]?.id === id, run: () => shift(-1) },
    { label: "Move down", disabled: current().at(-1)?.id === id, run: () => shift(1) },
    "sep",
    { label: "Remove folder", hint: "Keep channels", run: () => save(current().filter((f) => f.id !== id)) },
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
  const group = siblings(drop.folder);
  if (drop.anchor != null && (!group.includes(drop.anchor) || drop.anchor === id)) return;
  if (drop.folder && !current().some((f) => f.id === drop.folder)) return;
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
    if (folderOf(current(), id) !== drop.folder || current().some((f) => f.id === drop.folder && f.collapsed)) {
      save(fileChannel(current(), id, drop.folder));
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
