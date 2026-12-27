// Preserve the visual slots around the selection. Closing on the right drops the
// last slot. Closing on the left (including the last active tab) drops the first.
export interface TabOrder {
  tabs: number[];
  active: number | null;
}

export function closeOffset(before: TabOrder, after: TabOrder): number | null {
  if (before.active === null || after.active === null || after.tabs.length >= before.tabs.length) return null;
  const from = before.tabs.indexOf(before.active);
  const to = after.tabs.indexOf(after.active);
  if (from < 0 || to < 0) return null;

  // Accept one or more removals, but never a move, insertion or unrelated selection.
  let index = 0;
  let successor: number | undefined;
  for (const id of after.tabs) {
    index = before.tabs.indexOf(id, index);
    if (index < 0) return null;
    if (index >= from) successor ??= id;
    index++;
  }
  return (successor ?? after.tabs.at(-1)) === after.active ? from - to : null;
}

export function slotEdges(left: number, right: number, width: number) {
  // Only keep blank space inside the old viewport. Once all the remaining
  // slots fit, neither edge should create scrollable overflow.
  return {
    leading: Math.max(0, left),
    trailing: Math.max(0, width - right),
    scroll: Math.max(0, -left),
  };
}
