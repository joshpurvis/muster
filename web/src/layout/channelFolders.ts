// The sidebar's channel folders. Every window shares them (`channel_folders`); a backend that
// doesn't keep them leaves each window its own (`sidebar.folders`). The channel order comes from
// channel.reorder either way.
export interface ChannelFolder {
  id: number;
  name: string;
  collapsed: boolean;
  members: number[];
}

export function readFolders(value: unknown, channels: number[]): ChannelFolder[] {
  if (!Array.isArray(value)) return [];
  const available = new Set(channels);
  const seen = new Set<number>();
  const folders: ChannelFolder[] = [];
  for (const f of value) {
    if (!Number.isSafeInteger(f?.id) || f.id <= 0 || seen.has(f.id) ||
        typeof f.name !== "string" || !f.name.trim() || !Array.isArray(f.members)) continue;
    seen.add(f.id);
    folders.push({
      id: f.id, name: f.name.trim(), collapsed: f.collapsed === true,
      members: f.members.filter((id: number) => available.delete(id)),
    });
  }
  return folders;
}

export function folderOf(folders: ChannelFolder[], channel: number) {
  return folders.find((f) => f.members.includes(channel))?.id ?? 0;
}

export function fileChannel(folders: ChannelFolder[], channel: number, folder: number) {
  return folders.map((f) => {
    if (f.id === folder) return {
      ...f, collapsed: false, members: f.members.includes(channel) ? f.members : [...f.members, channel],
    };
    return f.members.includes(channel) ? { ...f, members: f.members.filter((id) => id !== channel) } : f;
  });
}

// The changes below are made again on the newest list when another window changed it first
// (shared_folders.ts), so making one twice must give the same list as making it once.
export type FolderChange = (folders: ChannelFolder[]) => ChannelFolder[];

/** Put a new folder first. Its id moves on if another window took it meanwhile. */
export const addFolder = (id: number, name: string): FolderChange => (folders) => {
  const taken = folders.some((f) => f.id === id);
  if (taken && folders.some((f) => f.name === name)) return folders;
  const free = taken ? Math.max(...folders.map((f) => f.id)) + 1 : id;
  return [{ id: free, name, collapsed: false, members: [] }, ...folders];
};

export const changeFolder = (id: number, patch: Partial<Pick<ChannelFolder, "name" | "collapsed">>): FolderChange =>
  (folders) => folders.map((f) => f.id === id ? { ...f, ...patch } : f);

export const removeFolder = (id: number): FolderChange => (folders) => folders.filter((f) => f.id !== id);

/** Move folder `id` just before (or after) folder `beside`. */
export const placeFolder = (id: number, beside: number, after: boolean): FolderChange => (folders) => {
  const moved = folders.find((f) => f.id === id);
  const rest = folders.filter((f) => f.id !== id);
  const at = rest.findIndex((f) => f.id === beside);
  if (!moved || at < 0) return folders;
  rest.splice(at + (after ? 1 : 0), 0, moved);
  return rest;
};

/** The folders to show in a window with the channels `here`: those with one of them, plus the
 * empty ones (no channel in any window) to drop into. One whose channels are all in other windows
 * stays out, and a window without channels shows only folders `made` in it. */
export function foldersShown(folders: ChannelFolder[], here: ReadonlySet<number>, live: ReadonlySet<number>,
  made: ReadonlySet<number>): ChannelFolder[] {
  return folders.filter((f) => made.has(f.id) || f.members.some((id) => here.has(id)) ||
    (here.size > 0 && !f.members.some((id) => live.has(id))));
}

export interface ChannelDrop {
  folder: number; // 0 is outside all folders
  anchor?: number;
  after?: boolean;
}

/** Reuse just the slots of the moved channel and its destination siblings. Channels
 * in other windows and other folders keep their relative positions. */
export function channelOrder(all: number[], siblings: number[], channel: number, drop: ChannelDrop) {
  const next = siblings.filter((id) => id !== channel);
  const index = drop.anchor == null ? next.length : next.indexOf(drop.anchor);
  if (index < 0 || !all.includes(channel)) return all;
  next.splice(index + (drop.after ? 1 : 0), 0, channel);
  const slots = new Set(next);
  let i = 0;
  return all.map((id) => slots.has(id) ? next[i++] : id);
}
