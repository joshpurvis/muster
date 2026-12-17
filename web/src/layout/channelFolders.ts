// Folders belong to the window. The channel order still comes from channel.reorder.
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
