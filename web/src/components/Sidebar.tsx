import { useRef, useState } from "preact/hooks";
import {
  activeChannelId, agents, agentsSupported, channelLayout, channelsPanelOpen, hereIds, meta, overlay,
  prefs, schedules, schedulesSupported, sessionsByChannel, unread, updateSidebar, windowChannels,
  workspaceById,
} from "../state.ts";
import type { Channel } from "../types.ts";
import { FolderHeader, moveItems, NewFolder } from "./ChannelFolders.tsx";
import { channelDrag } from "./channelDrag.ts";
import { folderOf } from "../layout/channelFolders.ts";
import * as A from "../actions.ts";
import { SIDEBAR_MAX, SIDEBAR_MIN, sidebarWidth } from "../layout/channels.ts";
import { allSessions } from "../layout/tree.ts";
import { drag } from "../layout/dnd.tsx";
import {
  IconArchive, IconChannels, IconChevron, IconClock, IconFolder, IconMore, IconNote, IconPlus, IconShieldAlert, IconSpark,
} from "../icons.tsx";
import { notes, notesSupported } from "../notes.ts";
import { endedSupported } from "../ended.ts";
import { cardKey, channelActivity, sessionSummary, otherName, rowChip, type RowChip as Chip, sidebarRows, type SidebarRow } from "../sidebar.ts";
import { cx, tildify } from "../util.ts";
import { InlineEdit } from "./common.tsx";
import { contextMenu, openMenuAt, type MenuItem } from "./Menu.tsx";
import { Feed, useNow } from "./Agents.tsx";
import { UsageCard } from "./AccountProfiles.tsx";
import { NeedsYou, scheduleHeaderItems, SchedulesPausedNotice } from "./Schedules.tsx";
import {
  AgentCard, agentCard, agentFacts, channelHere, closeCard, hoverCard, leaveCard, openCardByKey,
  rowAgentAction, rowFocusOut, rowMenuItems,
} from "./AgentCard.tsx";

/** Wide rows add elapsed time, cache warnings, schedule counts and tab counts. */
const WIDE = 300;

function channelViewItems(): MenuItem[] {
  const side = channelLayout.peek()!.sidebar;
  return [
    { label: side.channels ? "Hide channels" : "Show channels", keys: "Alt+Shift+G", run: A.toggleChannelsPanel },
    { label: "Hide sidebar", keys: "Alt+G", run: A.toggleSidebar },
  ];
}

/** The Channels header's ⋯ (and its right-click): new channel, agent and schedule, the schedules'
 * pause and settings, session communication, and hiding. */
function headerItems(newFolder: () => void): MenuItem[] {
  const ag = agentsSupported.value;
  const sch = scheduleHeaderItems();
  return [
    { label: "New channel…", keys: "Alt+Shift+N", run: () => A.newTabDialog() },
    { label: "New folder…", run: newFolder },
    ...(ag ? ["sep" as const, { label: "New agent…", run: () => A.newAgentDialog() }] : []),
    ...sch,
    ...(ag ? [{ label: "Session communication…", run: () => (overlay.value = { kind: "communication" }) }] : []),
    "sep",
    ...channelViewItems(),
  ];
}

/** One list of channels; an agent lives in its channel's row. Messages and Usage sit under it. */
export function Sidebar() {
  const ref = useRef<HTMLElement>(null);
  const side = channelLayout.value?.sidebar;
  const now = useNow();
  if (!side) return null;
  const resize = (e: PointerEvent) => {
    if (e.button !== 0 || !ref.current) return;
    e.preventDefault();
    const left = ref.current.getBoundingClientRect().left;
    const move = (ev: PointerEvent) => updateSidebar({ width: sidebarWidth(ev.clientX - left) });
    const done = () => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", done);
      removeEventListener("pointercancel", done);
      removeEventListener("blur", done);
      document.body.classList.remove("resizing-col");
    };
    closeCard();
    document.body.classList.add("resizing-col");
    addEventListener("pointermove", move);
    addEventListener("pointerup", done);
    addEventListener("pointercancel", done);
    addEventListener("blur", done);
  };
  return (
    <aside ref={ref} class={cx("sidebar", side.width >= WIDE && "wide")} aria-label="Channels and agents"
      style={{ display: side.hidden ? "none" : undefined, "--sidebar-w": `${side.width}px` }}>
      <ChannelsPanel now={now} />
      {agentsSupported.value && <Feed now={now} />}
      <UsageCard />
      <div class="sidebar-edge" role="separator" aria-label="Sidebar width" aria-orientation="vertical"
        aria-valuemin={SIDEBAR_MIN} aria-valuemax={SIDEBAR_MAX} aria-valuenow={side.width} tabIndex={0}
        data-tip="Drag to see tab counts, elapsed time and schedules"
        onPointerDown={resize} onDblClick={() => updateSidebar({ width: sidebarWidth(NaN) })}
        onKeyDown={(e) => {
          if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
          e.preventDefault();
          updateSidebar({ width: e.key === "Home" ? SIDEBAR_MIN : e.key === "End" ? SIDEBAR_MAX :
            sidebarWidth(side.width + (e.key === "ArrowRight" ? 20 : -20)) });
        }} />
    </aside>
  );
}

/** The window's channels in their saved order, each agent in its channel's row, with the
 * "Needs you" box above them while anything waits for the human. */
function ChannelsPanel({ now }: { now: number }) {
  const open = channelsPanelOpen.value;
  const [creating, create] = useState(false);
  const newFolder = () => {
    updateSidebar({ channels: true });
    create(true);
  };
  const header = () => headerItems(newFolder);
  const folders = channelLayout.value?.sidebar.folders ?? [];
  const list = windowChannels.value;
  const rows = sidebarRows(list, agentsSupported.value ? agents.value : []);
  const groups = new Map<number, SidebarRow[]>();
  for (const row of rows) {
    const id = row.channel ? folderOf(folders, row.channel.id) : -1;
    if (!groups.has(id)) groups.set(id, []);
    groups.get(id)!.push(row);
  }
  const renderRows = (group: number) => groups.get(group)?.map((r) =>
    <Row key={r.key} row={r} group={group} context={r.channel ? qualifier(r.channel, list) : null} now={now} />);
  const fallback = channelLayout.value?.layouts[0];
  return (
    <section class="channels-panel" aria-label="Channels" {...contextMenu(header)}>
      <div class="ap-head">
        <button type="button" class="sidebar-heading" aria-expanded={open} onClick={A.toggleChannelsPanel}>
          <IconChevron size={12} class={open ? "open" : ""} /><IconChannels size={14} /><span>Channels</span>
          <span class="ap-count">{list.length}</span>
        </button>
        <button type="button" class="ap-icon-btn" aria-label="New folder" data-tip="New channel folder"
          onClick={newFolder}><IconFolder size={14} /></button>
        <button type="button" class="ap-icon-btn" aria-label="New channel" data-tip="New channel" data-keys="Alt+Shift+N"
          onClick={() => A.newTabDialog()}><IconPlus size={13} /></button>
        <button type="button" class="ap-icon-btn ap-head-more" aria-label="Channels menu" aria-haspopup="menu"
          data-tip={agentsSupported.value ? "New agent or schedule, pause all, settings" : "New channel"}
          onClick={(e) => openMenuAt(e.currentTarget, header(), { minWidth: 210, alignRight: false })}>
          <IconMore size={13} />
        </button>
      </div>
      {open && <SchedulesPausedNotice />}
      {open && <div class="channels-scroll">
        <NeedsYou now={now} openAgent={openCardByKey} />
        <nav aria-label="Channels" onKeyDown={(e) => {
          const t = e.target as HTMLElement;
          if (!t.matches(".channel-select, .folder-toggle")) return;
          const id = Number(t.closest<HTMLElement>(".channel-row")?.dataset.agentId);
          if (id && cardKey(e.key, "row") === "open") {
            e.preventDefault();
            return openCardByKey(id);
          }
          if (e.key === "Escape" && agentCard.peek()) return closeCard();
          if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(e.key)) return;
          e.preventDefault();
          const all = [...e.currentTarget.querySelectorAll<HTMLButtonElement>(".channel-select, .folder-toggle")];
          const i = all.indexOf(t as HTMLButtonElement);
          all[e.key === "Home" ? 0 : e.key === "End" ? all.length - 1 :
            Math.max(0, Math.min(all.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))]?.focus();
        }}>
          {creating && <NewFolder done={() => create(false)} />}
          {folders.map((f) => {
            const ids = (groups.get(f.id) ?? []).map((r) => r.channel!.id);
            return <div key={f.id} class="channel-folder">
              <FolderHeader folder={f} ids={ids} />
              {!f.collapsed && (ids.length ? renderRows(f.id) :
                <div class="folder-empty" data-folder={f.id}>Drop channels here</div>)}
            </div>;
          })}
          {folders.length > 0 && <div class="unfiled-head" data-folder="0">Unfiled</div>}
          {renderRows(0)}
          {renderRows(-1)}
          {!rows.length && <div class="ap-empty">
            Keep a project's terminals, notes and panels together.
            <button type="button" class="side-create" onClick={() => A.newTabDialog()}><IconPlus size={12} /> New channel</button>
          </div>}
          {/* Opens the notes list (every note, newest first, type to filter), not the old Notes
              workspace, whose tabs only held notes that had no channel when channels came in. */}
          {notesSupported.value && <button type="button" class={cx("channel-select channel-fallback", activeChannelId.value === 0 && "active")}
            {...contextMenu(() => [
              { label: "New note", run: () => A.newNote() },
              ...(fallback ? [{ label: "Show unfiled note tabs", run: () => A.openChannel(0) }] : []),
              "sep",
              ...channelViewItems(),
            ])}
            aria-haspopup="dialog" data-tip="Find and open any note" onClick={A.openNotesList}>
            <IconNote size={13} /><span>Notes</span><span class="channel-count">{notes.value.size}</span>
          </button>}
          {/* Every closed tab, newest first, all channels and accounts (docs/UI.md "Archived sessions"). */}
          {endedSupported.value && <button type="button" class="channel-select channel-fallback"
            {...contextMenu(channelViewItems)}
            aria-haspopup="dialog" data-tip="Closed tabs from every channel, newest first" onClick={A.openEndedSessions}>
            <IconArchive size={13} /><span>Archived sessions</span>
          </button>}
        </nav>
      </div>}
    </section>
  );
}

/** Without project headings, channels sharing a name show what tells them apart. */
function qualifier(c: Channel, list: Channel[]): string | null {
  const same = list.filter((x) => x.name === c.name);
  if (same.length < 2) return null;
  if (c.branch && same.filter((x) => x.branch === c.branch).length === 1) return c.branch;
  if (same.some((x) => x.cwd !== c.cwd)) return tildify(c.cwd, meta.value.home);
  return null;
}

function channelItems(c: Channel, rename: () => void): MenuItem[] {
  return [
    { label: "Rename", run: rename },
    { label: "New tab", run: () => { if (channelHere(c.id)) { A.openChannel(c.id, false); A.newTabHere(); } } },
    { label: "New note", run: () => { if (channelHere(c.id)) { A.openChannel(c.id, false); A.newNote(); } } },
    { label: "Permissions…", run: () => A.openPermissions(c.id) },
    { label: "Copy folder path", run: () => A.copy(c.cwd, "Path copied") },
    { label: "New channel in this project…",
      run: () => A.newTabDialog(false, workspaceById.peek().get(c.workspace_id)?.path ?? c.cwd) },
    "sep",
    ...moveItems(c.id),
    "sep",
    { label: "Archive channel…", danger: true, run: () => A.archiveChannelAsk(c) },
  ];
}

/** A click's agent action waits this long, so a double-click (rename) never starts or moves it:
 * longer than GTK's default double-click time (400 ms), which Muster's window uses. */
const DOUBLE_MS = 450;

/** A channel (with its agent, if one owns it), or an agent whose channel isn't in this window. */
function Row({ row, group, context, now }: { row: SidebarRow; group: number; context: string | null; now: number }) {
  const { channel: c, agent: a } = row;
  const [editing, setEditing] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const clickTimer = useRef(0);
  const items = c ? sessionsByChannel.value.get(c.id) ?? [] : [];
  const dragged = useRef(false);
  const facts = a ? agentFacts(a, now) : null;
  const activity = channelActivity(c ? items : facts?.s ? [facts.s] : [], facts?.st.label);
  const { state, label: status, attention } = activity;
  const ownerOnly = facts && (!c || !items.some((s) => s.state !== "exited" && s.id !== a?.session_id));
  const active = !!c && activeChannelId.value === c.id;
  const count = c && channelLayout.value?.layouts[c.id] ? allSessions(channelLayout.value.layouts[c.id].root).length : 0;
  const d = drag.value;
  const menu = (): MenuItem[] => {
    const own = c ? channelItems(c, () => setEditing(true)) : [];
    const items = [...own, ...(own.length ? ["sep" as const] : []), ...channelViewItems()];
    return a ? rowMenuItems(a, c, items) : items;
  };
  const cardOpen = !!a && agentCard.value?.agent === a.id;
  const chip = a && schedulesSupported.value ? rowChip(a.id, schedules.value, prefs.value.hiddenRuns) : null;
  const other = otherName(c, a);
  const name = c?.name ?? a!.name;
  const label = [
    a ? `${name}${other ? `, agent ${other}` : ", agent"}` : name,
    ownerOnly ? facts.status : status,
    ownerOnly ? null : items.map(sessionSummary).join(" · "),
    facts?.cold ? "prompt cache likely expired" : null,
    c ? `${count} ${count === 1 ? "tab" : "tabs"}` : "no channel in this window",
    chip?.label,
  ].filter(Boolean).join(", ");
  // The channel opens at once; starting or bringing back its agent waits out a double-click.
  const open = (e: MouseEvent) => {
    clearTimeout(clickTimer.current);
    // The second click of a double-click: it renames (dblclick), nothing more.
    if ((dragged.current && e.detail > 0) || e.detail >= 2) return;
    if (c) A.openChannel(c.id);
    const act = a ? rowAgentAction(a, c, hereIds.peek()) : null;
    if (!act) return;
    if (!c || e.detail === 0) return act();
    const id = a!.id, ch = c.id;
    clickTimer.current = setTimeout(() => {
      // Its channel archived, the agent removed, or another channel opened meanwhile: nothing to do.
      if (activeChannelId.peek() !== ch || !windowChannels.peek().some((x) => x.id === ch) || !agents.peek().some((x) => x.id === id)) return;
      act();
    }, DOUBLE_MS);
  };
  const rename = () => {
    clearTimeout(clickTimer.current);
    setEditing(true);
  };
  return <div ref={ref} class={cx("channel-row", active && "active", c && unread.value.has(c.id) && !active && "unread",
    c && d?.channel === c.id && "channel-drop", a && "agent-row", cardOpen && "card-open")}
    data-group={group} data-channel-id={c?.id} data-agent-id={a?.id} data-agent={a?.name}
    onMouseEnter={a ? () => { if (!document.body.classList.contains("dragging")) hoverCard(a.id); } : undefined} onMouseLeave={a ? leaveCard : undefined}
    onFocusOut={a ? (e) => rowFocusOut(a.id, e.currentTarget, e.relatedTarget as HTMLElement | null) : undefined}
    {...contextMenu(menu)}>
    {editing && c ? <div class="channel-rename"><InlineEdit fields={[{ value: c.name, label: "Channel name" }]}
      onCommit={([n]) => { setEditing(false); A.renameChannel(c.id, n); }} onCancel={() => setEditing(false)} /></div> :
      <button type="button" class="channel-select" aria-current={active ? "page" : undefined}
        aria-label={label}
        aria-haspopup={a ? "dialog" : undefined} aria-expanded={a ? cardOpen : undefined}
        aria-controls={cardOpen ? `agent-card-${a!.id}` : undefined} aria-keyshortcuts={a ? "ArrowRight" : undefined}
        data-tip={a ? undefined :
          [label, tildify(c!.cwd, meta.value.home), c!.branch].filter(Boolean).join(" · ")}
        onPointerDown={c ? (e) => {
          dragged.current = false;
          channelDrag(e, c.id, () => { dragged.current = true; clearTimeout(clickTimer.current); });
        } : undefined}
        onClick={open} onDblClick={c ? () => { if (!dragged.current) rename(); } : undefined}>
        <span aria-hidden="true" class={cx("dot", state ? `st-${state}` : "dot-none",
          facts?.st.asleep && ownerOnly && "dot-asleep")} />
        {context ? <span class="channel-label">
          <span class="channel-name">{name}{other && <span class="channel-agent"> {other}</span>}</span>
          <span class="channel-context">{context}</span></span> :
          <span class="channel-name">{name}{other && <span class="channel-agent"> {other}</span>}</span>}
        <span class={cx("row-state", attention > 0 && "attention", state === "working" && "busy",
          (state === "error" || state === "stuck") && "failed")}>
          {status}{ownerOnly && <span class="row-wide">{facts.time && ` · ${facts.time}`}</span>}
        </span>
        {facts?.cold && <span class="row-wide ap-cold row-cold">cold</span>}
        {chip && <RowChip chip={chip} onClick={() => openCardByKey(a!.id)} />}
        {c && <span class="row-wide channel-count" aria-label={`${count} tabs`}>{count}</span>}
      </button>}
    <button type="button" class="ap-icon-btn channel-more" aria-label={`Menu for ${name}`} aria-haspopup="menu"
      onClick={(e) => openMenuAt(e.currentTarget, menu(), { alignRight: false, minWidth: a ? 200 : undefined })}><IconMore size={12} /></button>
    {cardOpen && <AgentCard a={a!} channel={c} tabs={count} menuItems={menu} anchor={ref} now={now} />}
  </div>;
}

/** The row's chip: amber while a schedule waits for approval, red while a run failed (always
 * shown); otherwise a clock with the schedule count (wide sidebar only). */
function RowChip({ chip, onClick }: { chip: Chip; onClick: () => void }) {
  return (
    <span class={cx("row-chip", `row-chip-${chip.tone}`, chip.tone === "plain" && "row-wide")} data-tip={chip.label}
      aria-hidden="true"
      onClick={(e) => {
        // The chip sits in the row's button: it opens the card instead of the channel.
        e.stopPropagation();
        onClick();
      }}>
      {chip.tone === "bad" ? <IconShieldAlert size={10} /> : chip.tone === "wait" ? <IconSpark size={10} /> : <IconClock size={10} />}
      {chip.count}
    </span>
  );
}
