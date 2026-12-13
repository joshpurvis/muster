// One group: its tab strip (always shown; a tab is one session) + the active tab's terminal
// (+ approval banner, exited bar, find bar). The top-right group's strip also carries the
// window controls.
import { type Addon, addons, addonLabels, addonTitle, pinnedLabel, reloadAddonFrame } from "../addons.ts";
import { addonTab, isPinnedTab } from "./tree.ts";
import { KitIcon } from "../panels/KitIcon.tsx";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { noteId, noteTab, panelId, panelTab, type PaneNode, PRS_TAB, QUESTIONS_TAB } from "./tree.ts";
import { PanelSlot, reloadPanel } from "../panels/PanelView.tsx";
import { NoteView } from "../components/NoteView.tsx";
import { QuestionsView } from "../components/QuestionsView.tsx";
import { PrsView } from "../components/PrsView.tsx";
import { prTabCount } from "../prs.ts";
import { openQuestionCount, questionTabCount } from "../questions.ts";
import { notes, notesSupported } from "../notes.ts";
import type { NoteInfo } from "../types.ts";
import {
  accountProfiles,
  agentBySession,
  altHeld,
  agents,
  cacheNow,
  channelById,
  coldDismissed,
  confirmClose,
  meta,
  renaming,
  sessions,
  panels,
  sessionsByChannel,
  unread,
  windowId,
  windowPrefs,
  windowsSupported,
  workspaceById,
  windowChannels,
  tabChannel,
  questionsShown,
  prsShown,
} from "../state.ts";
import {
  addDismissal, CACHE_DOT_LABEL, cacheDot, coldKey, coldText, DEFAULT_CACHE_TTL, idleFor, idleText, isCold, ttlFor, ttlText,
  wakeCold,
} from "../cache.ts";
import type { Channel, Panel, SessionInfo, SessionKind } from "../types.ts";
import { profileName } from "../account_profiles.ts";
import {
  asleepText,
  isAsleep,
  OPENROUTER_BADGE,
  quietWaitingText,
  sessionOnOpenRouter,
  wakeFailedText,
} from "../agents.ts";
import { STATE_LABEL } from "../types.ts";
import { connStatus } from "../rpc.ts";
import * as A from "../actions.ts";
import * as terms from "../terms.ts";
import { drag, startTabDrag } from "./dnd.tsx";
import { InlineEdit, SessionDot } from "../components/common.tsx";
import { type MenuItem, openMenu, openMenuAt } from "../components/Menu.tsx";
import { PermBadge } from "../components/Permissions.tsx";
import { moveMenu, MoveTargets, WindowControls } from "../components/WindowControls.tsx";
import {
  IconBranch,
  IconCheck,
  IconChevronDown,
  IconAntigravity,
  IconCodex,
  IconMail,
  IconMaximize,
  IconMinimize,
  IconNote,
  IconZap,
  IconPlus,
  IconPanel,
  IconPin,
  IconRestart,
  IconShield,
  IconSpark,
  IconSplitDown,
  IconSplitRight,
  IconTerminal,
  IconX,
  KindIcon,
} from "../icons.tsx";
import { cx, tildify } from "../util.ts";
import { type TabLabel, tabLabel, tabText } from "../model.ts";

export function spawnMenuItems(onPick: (k: SessionKind) => void): MenuItem[] {
  return [
    { label: "Claude", icon: <IconSpark size={14} />, accel: "1", run: () => onPick("claude") },
    { label: "Codex", icon: <IconCodex size={14} />, accel: "2", run: () => onPick("codex") },
    { label: "Shell", icon: <IconTerminal size={14} />, accel: "3", run: () => onPick("shell") },
    { label: "Antigravity", icon: <IconAntigravity size={14} />, accel: "4", run: () => onPick("antigravity") },
  ];
}

/** A tab shows its session name; the channel name lives in the sidebar. */
export function labelOf(s: SessionInfo): TabLabel {
  return tabLabel(s);
}

/** "Split right ▸" / "Split down ▸": move this tab into a new group, or a new terminal there. */
function splitMenu(
  s: SessionInfo,
  side: "right" | "bottom",
  paneId: string,
  tabsInGroup: number,
): MenuItem[] {
  return [
    {
      label: "Move this tab",
      disabled: tabsInGroup < 2,
      run: () => A.splitWithTab(s.id, side),
    },
    "sep",
    { header: "New terminal in this task" },
    ...spawnMenuItems((k) => A.spawn(s.channel_id, k, { type: "split", side, group: paneId })),
  ];
}

function tabMenu(s: SessionInfo, c: Channel | undefined, paneId: string, tabsInGroup: number): MenuItem[] {
  const last = (sessionsByChannel.value.get(s.channel_id) ?? []).every((x) => x.id === s.id);
  const items: MenuItem[] = [
    { label: "Rename", keys: "F2", run: () => A.startRename(s.id) },
  ];
  if (c) {
    items.push(
      { label: "Permissions…", icon: <IconShield size={14} />, run: () => A.openPermissions(c.id) },
      "sep",
      { label: "Copy path", run: () => A.copy(s.live_cwd || s.cwd || c.cwd, "Path copied") },
    );
    if (c.branch) {
      items.push({
        label: "Copy branch",
        icon: <IconBranch size={14} />,
        run: () => A.copy(c.branch!, "Branch copied"),
      });
    }
  }
  items.push(
    "sep",
    {
      label: "New terminal in this task",
      icon: <IconPlus size={14} />,
      keys: "Alt+N",
      submenu: spawnMenuItems((k) => A.spawn(s.channel_id, k, { type: "tab", group: paneId })),
    },
    {
      label: "Split right",
      icon: <IconSplitRight size={14} />,
      submenu: splitMenu(s, "right", paneId, tabsInGroup),
    },
    {
      label: "Split down",
      icon: <IconSplitDown size={14} />,
      submenu: splitMenu(s, "bottom", paneId, tabsInGroup),
    },
  );
  items.push({ label: "Fullscreen", icon: <IconMaximize size={14} />, keys: "Alt+Shift+Z", run: () => A.toggleFullscreen(s.id) });
  if (windowsSupported.value && windowId.value !== null) {
    items.push({ label: "Move to window", submenu: moveMenu(s.id) });
  }
  items.push({ label: "Move to channel", submenu: channelMoveMenu(s.id) });
  const owner = agents.value.find((a) => a.session_id === s.id);
  if (A.canSwitchAccount(owner)) {
    items.push({ label: "Switch account…", run: () => A.switchAgentAccount(owner.name) });
  }
  items.push(...A.pendingMoveItems(owner));
  items.push(
    "sep",
    {
      label: "Restart",
      icon: <IconRestart size={14} />,
      run: () => A.restartOrInterruptAsk(s.id, "restart"),
    },
    {
      label: "Interrupt",
      disabled: s.state === "exited",
      run: () => A.restartOrInterruptAsk(s.id, "interrupt"),
    },
    { label: "Review queued prompts", disabled: s.queued === 0, run: () => A.reviewQueue(s.id) },
    "sep",
    { label: "Close tab", keys: "Alt+W", danger: true, run: () => A.closeTab(s.id) },
  );
  if (c && last && c.owns_worktree) {
    items.push({ label: "Close + remove worktree…", danger: true, run: () => A.closeTaskRemoveWorktree(c) });
  }
  return items;
}

/** Right-click menu of a group's terminal (also over programs that track the mouse). */
function bodyMenu(
  paneId: string,
  s: SessionInfo,
  multi: boolean,
  zoomed: boolean,
  tabsInGroup: number,
  full: boolean,
): MenuItem[] {
  const term = terms.terminal(s.id);
  const sel = term?.getSelection() ?? "";
  const items: MenuItem[] = [
    { label: "Copy", keys: "Ctrl+Shift+C", disabled: !sel, run: () => A.copy(sel) },
    { label: "Paste", keys: "Ctrl+Shift+V", run: () => A.pasteClipboard(s.id) },
    { label: "Find…", keys: "Ctrl+Shift+F", run: () => (A.findOpen.value = { sid: s.id }) },
    "sep",
    {
      label: "New terminal in this task",
      icon: <IconPlus size={14} />,
      keys: "Alt+N",
      submenu: spawnMenuItems((k) => A.spawn(s.channel_id, k, { type: "tab", group: paneId })),
    },
    {
      label: "Split right",
      icon: <IconSplitRight size={14} />,
      submenu: splitMenu(s, "right", paneId, tabsInGroup),
    },
    {
      label: "Split down",
      icon: <IconSplitDown size={14} />,
      submenu: splitMenu(s, "bottom", paneId, tabsInGroup),
    },
  ];
  if ((multi || zoomed) && !full) {
    items.push({
      label: zoomed ? "Restore layout" : "Zoom group",
      icon: zoomed ? <IconMinimize size={14} /> : <IconMaximize size={14} />,
      keys: "Alt+Z",
      run: () => {
        A.focusGroup(paneId);
        A.zoomToggle();
      },
    });
  }
  items.push({
    label: full ? "Exit fullscreen" : "Fullscreen",
    icon: full ? <IconMinimize size={14} /> : <IconMaximize size={14} />,
    keys: "Alt+Shift+Z",
    run: () => A.toggleFullscreen(s.id),
  });
  items.push(
    "sep",
    { label: "Rename", run: () => A.startRename(s.id, "terminal") },
    {
      label: "Restart",
      icon: <IconRestart size={14} />,
      run: () => A.restartOrInterruptAsk(s.id, "restart"),
    },
    {
      label: "Interrupt",
      disabled: s.state === "exited",
      run: () => A.restartOrInterruptAsk(s.id, "interrupt"),
    },
    { label: "Review queued prompts", disabled: s.queued === 0, run: () => A.reviewQueue(s.id) },
    { label: "Kill process", danger: true, disabled: s.state === "exited", run: () => A.killSession(s.id) },
    { label: "Close tab", keys: "Alt+W", danger: true, run: () => A.closeTab(s.id) },
  );
  return items;
}

export function Group(
  { pane, focused, zoomed, fullscreen, multi, controls }: {
    pane: PaneNode;
    focused: boolean;
    zoomed: boolean;
    /** This group's visible tab fills the window (no strip). */
    fullscreen: boolean;
    /** The window has 2+ groups. */
    multi: boolean;
    /** This strip carries the window controls (the top-right group). */
    controls: boolean;
  },
) {
  const all = sessions.value;
  const tabs = pane.tabs.filter((id) =>
    all.has(id) || panels.value.has(panelId(id) ?? -1) || notes.value.has(noteId(id) ?? -1) ||
    (id === QUESTIONS_TAB && questionsShown.value) || (id === PRS_TAB && prsShown.value) ||
    addons.value.some((a) => addonTab(a.id) === id)
  );
  const active = pane.active !== null ? all.get(pane.active) ?? null : null;
  const activeAddon = addons.value.find((a) => addonTab(a.id) === pane.active);
  const activeQuestions = pane.active === QUESTIONS_TAB && tabs.includes(QUESTIONS_TAB);
  const activePrs = pane.active === PRS_TAB && tabs.includes(PRS_TAB);
  const activePanel = pane.active !== null ? panels.value.get(panelId(pane.active) ?? -1) : undefined;
  const activeNote = pane.active !== null ? notes.value.get(noteId(pane.active) ?? -1) : undefined;
  const find = A.findOpen.value;
  const dragging = drag.value;

  // An asleep agent's tab: keys go to the daemon, which wakes it and types them once it is ready.
  const asleep = !!active && isAsleep(agentBySession.value.get(active.id), active);
  const onBodyKey = (e: KeyboardEvent) => {
    if (!active || active.state !== "exited" || asleep) return;
    if (!(e.target as HTMLElement).closest?.(".term-host") || e.isComposing) return;
    if (e.key === "Enter" && !e.altKey && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      e.stopPropagation();
      A.restartSession(active.id);
    }
  };

  const onContext = (e: MouseEvent) => {
    if (!active || (e.target as HTMLElement).closest?.(".approval, .exited-bar, .input-paused-bar, .cache-bar, .findbar, input")) return;
    // Never the browser's own menu over a terminal. The right button is Muster's even over a
    // program that tracks the mouse; terms.ts keeps its reports from the program.
    e.preventDefault();
    A.focusGroup(pane.id);
    openMenu({ x: e.clientX, y: e.clientY, items: bodyMenu(pane.id, active, multi, zoomed, tabs.length, fullscreen) });
  };

  return (
    <div
      class={cx("pane", focused && "focused", zoomed && "zoomed", fullscreen && "fullscreen", dragging && "drop-target")}
      data-pane={pane.id}
      onPointerDownCapture={() => A.focusGroup(pane.id)}
    >
      {!fullscreen && <TabStrip pane={pane} tabs={tabs} focused={focused} zoomed={zoomed} controls={controls} />}
      {fullscreen && (active || activeNote || activeQuestions || activeAddon) && (
        // Terminals keep Esc (agents and editors use it), so a terminal shown fullscreen gets
        // this way back (a note's editor keeps Esc too); a panel has the same button in its strip.
        <button
          type="button"
          class="fs-exit"
          data-tip="Exit fullscreen"
          data-keys="Alt+Shift+Z"
          aria-label="Exit fullscreen"
          onPointerDown={(e) => e.stopPropagation()}
          onClick={() => {
            A.exitFullscreen();
            A.focusActiveTerminalSoon();
          }}
        >
          <IconMinimize size={13} />
        </button>
      )}
      <div
        class={cx("pane-body", active?.state === "exited" && "exited")}
        data-pane-body={pane.id}
        onKeyDownCapture={onBodyKey}
        onContextMenu={onContext}
      >
        {active && (active.state === "needs_approval" || active.state === "asking_question") && (
          <ApprovalBanner s={active} />
        )}
        {active && find?.sid === active.id && <FindBar sid={active.id} />}
        {active && <TermHost sid={active.id} />}
        {activePanel && <PanelSlot key={activePanel.id} id={activePanel.id} />}
        {activeQuestions && <QuestionsView />}
        {activePrs && <PrsView />}
        {activeAddon && <PanelSlot key={activeAddon.id} id={addonTab(activeAddon.id)} />}
        {tabs.map((t) => noteId(t)).filter((n): n is number => n !== null).map((n) => (
          <NoteView key={n} id={n} hidden={n !== activeNote?.id} />
        ))}
        {active && active.input_interrupted && active.state !== "exited" && <InputPausedBar s={active} />}
        {active && isCold(active, cacheNow()) && !coldDismissed.value.includes(coldKey(active)) && (
          <CacheBar s={active} />
        )}
        {active && active.state === "exited" && (asleep ? <AsleepBar s={active} /> : <ExitedBar s={active} />)}
        {active && connStatus.value !== "open" && (
          <div class="term-veil" role="status">
            <span>
              <span class="conn-dot" /> Disconnected · reconnecting. Typing is paused.
            </span>
          </div>
        )}
      </div>
    </div>
  );
}

function TermHost({ sid }: { sid: number }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const host = ref.current!;
    terms.mount(sid, host);
    return () => terms.unmount(sid, host);
  }, [sid]);
  return <div class="term-host" ref={ref} />;
}

function newTabMenu(paneId: string): MenuItem[] {
  return [
    { label: "New channel…", keys: "Alt+Shift+N", run: () => A.newTabDialog() },
    {
      label: "New worktree channel",
      icon: <IconBranch size={14} />,
      keys: "Ctrl+Shift+N",
      run: () => {
        A.focusGroup(paneId);
        A.newTabHere({ worktree: true, group: paneId });
      },
    },
    {
      label: "New terminal in this task",
      keys: "Alt+N",
      run: () => {
        A.focusGroup(paneId);
        A.spawnPicker();
      },
    },
    "sep",
    { header: "New tab here with" },
    ...spawnMenuItems((k) => A.newTabHere({ agent: k, group: paneId })),
    ...(notesSupported.value
      ? [
        "sep" as const,
        { label: "New note", icon: <IconNote size={14} />, run: () => A.newNote(paneId) },
        { label: "Notes…", run: () => A.openNotesList() },
      ]
      : []),
  ];
}

/** Shortcut hints occupy the existing icon slot, never the status dot or extra tab width. */
function TabIcon({ children, index, focused, size = 14 }: {
  children: ComponentChildren; index: number; focused: boolean; size?: number;
}) {
  const hint = altHeld.value && focused && index < 9;
  return <span class={cx("tab-icon", hint && "show-shortcut")} style={{ width: size, height: size }}>
    {children}
    {hint && <span class="tab-num" aria-hidden="true">{index + 1}</span>}
  </span>;
}

function TabStrip(
  { pane, tabs, focused, zoomed, controls }: {
    pane: PaneNode;
    tabs: number[];
    focused: boolean;
    zoomed: boolean;
    controls: boolean;
  },
) {
  const tabsRef = useRef<HTMLDivElement>(null);
  const moreRef = useRef<HTMLButtonElement>(null);
  const plusMoreRef = useRef<HTMLButtonElement>(null);
  const [overflow, setOverflow] = useState(false);
  const d = drag.value;

  // Overflow detection: re-measure on every render (tabs added/renamed) and on resize.
  const measure = () => {
    const el = tabsRef.current;
    if (el) setOverflow(el.scrollWidth > el.clientWidth + 1 && el.childElementCount > 1);
  };
  useLayoutEffect(measure);
  useEffect(() => {
    const el = tabsRef.current;
    if (!el) return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Keep the active tab visible when it changes (keyboard cycling, reveal, new tab).
  useLayoutEffect(() => {
    const el = tabsRef.current;
    const t = el?.querySelector<HTMLElement>(".tab.active");
    if (!el || !t) return;
    const r = t.getBoundingClientRect();
    const box = el.getBoundingClientRect();
    if (r.left < box.left) el.scrollLeft -= box.left - r.left + 8;
    else if (r.right > box.right) el.scrollLeft += r.right - box.right + 8;
  }, [pane.active, tabs.length, overflow]);

  const onWheel = (e: WheelEvent) => {
    const el = tabsRef.current;
    if (!el || el.scrollWidth <= el.clientWidth) return;
    // Vertical wheels scroll the strip sideways.
    if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      e.preventDefault();
      el.scrollLeft += e.deltaY;
    }
  };

  const openAll = () => {
    openMenuAt(
      moreRef.current!,
      [
        { header: `${tabs.length} tabs in this group` },
        ...tabs.map((id, i): MenuItem => ({
          label: id === QUESTIONS_TAB ? "Questions" : id === PRS_TAB ? "PRs to merge" : (addons.value.find((a) => addonTab(a.id) === id) ? addonTitle(addons.value.find((a) => addonTab(a.id) === id)!) : undefined) ?? panels.value.get(panelId(id) ?? -1)?.title ??
            notes.value.get(noteId(id) ?? -1)?.title ?? tabText(labelOf(sessions.value.get(id)!)),
          icon: isPinnedTab(id)
            ? <IconPin size={13} />
            : panelId(id) !== null
            ? <IconPanel size={13} />
            : noteId(id) !== null
            ? <IconNote size={13} />
            : <SessionDot s={sessions.value.get(id)!} />,
          keys: focused && i < 9 ? `Alt+${i + 1}` : undefined,
          checked: id === pane.active,
          run: () => A.revealSession(id),
        })),
      ],
      { alignRight: false, minWidth: 240 },
    );
  };

  // Roving focus: ←/→ (Home/End) select tabs, Enter goes to the terminal, F2 renames.
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.altKey || e.ctrlKey || e.metaKey || !(e.target as HTMLElement).matches?.(".tab")) return;
    const i = tabs.indexOf(pane.active ?? 0);
    let next = -1;
    if (e.key === "ArrowRight") next = (i + 1) % tabs.length;
    else if (e.key === "ArrowLeft") next = (i - 1 + tabs.length) % tabs.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = tabs.length - 1;
    else if (e.key === "Enter") {
      e.preventDefault();
      A.focusActiveTerminalSoon();
      return;
    } else if (e.key === "F2" && pane.active !== null && !isPinnedTab(pane.active)) {
      e.preventDefault();
      const note = noteId(pane.active);
      if (note !== null) A.startNoteRename(note);
      else A.startRename(pane.active);
      return;
    }
    if (next < 0 || !tabs[next]) return;
    e.preventDefault();
    A.revealSession(tabs[next], false);
    requestAnimationFrame(() =>
      tabsRef.current?.querySelector<HTMLElement>(`[data-tab-sid="${tabs[next]}"]`)?.focus()
    );
  };

  return (
    <div
      class={cx("tabstrip", focused && "focused", overflow && "overflowing", controls && "has-controls")}
      data-tabstrip={pane.id}
    >
      <div
        class="tabs"
        role="tablist"
        aria-label="Tabs"
        ref={tabsRef}
        onWheel={onWheel}
        onKeyDown={onKeyDown}
      >
        {tabs.map((id, i) => {
          if (id === QUESTIONS_TAB || id === PRS_TAB) {
            return <PinnedTab key={id} prs={id === PRS_TAB} index={i} paneId={pane.id} tabsInGroup={tabs.length} active={id === pane.active} focused={focused} />;
          }
          const addon = addons.value.find((a) => addonTab(a.id) === id);
          if (addon) return <PinnedTab key={id} addon={addon} index={i} paneId={pane.id} tabsInGroup={tabs.length} active={id === pane.active} focused={focused} />;
          const panel = panels.value.get(panelId(id) ?? -1);
          if (panel) return <PanelTab key={id} panel={panel} index={i} paneId={pane.id} tabsInGroup={tabs.length} active={id === pane.active} focused={focused} />;
          const note = notes.value.get(noteId(id) ?? -1);
          if (note) return <NoteTab key={id} note={note} index={i} paneId={pane.id} tabsInGroup={tabs.length} active={id === pane.active} focused={focused} />;
          const s = sessions.value.get(id)!;
          return (
          <GroupTab
            key={s.id}
            paneId={pane.id}
            s={s}
            index={i}
            tabsInGroup={tabs.length}
            active={s.id === pane.active}
            groupFocused={focused}
          />
          );
        })}
      </div>
      {overflow && (
        <button
          ref={moreRef}
          type="button"
          class="tab-more"
          data-tip="All tabs in this group"
          aria-label="All tabs in this group"
          onClick={openAll}
        >
          <span class="tab-more-count">{tabs.length}</span>
          <IconChevronDown size={12} />
        </button>
      )}
      <div class="tab-new">
        <button
          type="button"
          class="tab-add"
          data-tip="New tab (same folder)"
          data-keys="Alt+T"
          aria-label="New tab"
          onPointerDown={(e) => e.stopPropagation()}
          onClick={() => {
            A.focusGroup(pane.id);
            A.newTabHere({ group: pane.id });
          }}
        >
          <IconPlus size={14} />
        </button>
        <button
          ref={plusMoreRef}
          type="button"
          class="tab-add tab-add-more"
          data-tip="More ways to open a tab"
          aria-label="New tab options"
          onClick={() =>
            openMenuAt(plusMoreRef.current!, newTabMenu(pane.id), { alignRight: false, minWidth: 230 })}
        >
          <IconChevronDown size={12} />
        </button>
      </div>
      <div class="strip-spacer" />
      {d && focused && d.kind !== "questions" && <MoveTargets over={d.win} />}
      {zoomed && (
        <button
          type="button"
          class="zoom-badge"
          data-tip="Restore layout"
          data-keys="Alt+Z"
          onPointerDown={(e) => e.stopPropagation()}
          onClick={() => A.zoomToggle()}
        >
          zoomed
        </button>
      )}
      {controls && <WindowControls />}
    </div>
  );
}

function channelMoveMenu(tab: number): MenuItem[] {
  const current = tabChannel(tab);
  const items = windowChannels.value.filter((c) => c.id !== current).map((c) => ({
    label: `${workspaceById.value.get(c.workspace_id)?.name ?? "Project"} / ${c.name}`,
    run: () => A.moveTabToChannel(tab, c.id),
  }));
  return items.length ? items : [{ label: "No other channels in this window", disabled: true }];
}

function PanelTab({ panel, paneId, index, tabsInGroup, active, focused }: {
  panel: Panel; paneId: string; index: number; tabsInGroup: number; active: boolean; focused: boolean;
}) {
  const id = panelTab(panel.id);
  const menu: MenuItem[] = [
    { label: "Reload panel", icon: <IconRestart size={14} />, run: () => reloadPanel(panel.id) },
    { label: "Split right", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "right") },
    { label: "Split down", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "bottom") },
    { label: "Zoom group", keys: "Alt+Z", run: () => { A.focusGroup(paneId); A.zoomToggle(); } },
    { label: "Fullscreen", icon: <IconMaximize size={14} />, keys: "Alt+Shift+Z", run: () => A.toggleFullscreen(id) },
    ...(windowsSupported.value ? [{ label: "Move to window", submenu: moveMenu(id) }] : []),
    { label: "Move with terminal to channel", submenu: channelMoveMenu(id) },
    "sep",
    { label: "Close panel", keys: "Alt+W", run: () => A.closeTab(id) },
  ];
  return (
    <div class={cx("tab", "panel-tab", active && "active", active && focused && "focused", drag.value?.sid === id && "dragging")}
      role="tab" aria-selected={active} aria-label={panel.title} tabIndex={active ? 0 : -1}
      data-tab-sid={id} data-tip={`${panel.title} · Panel`}
      onPointerDown={(e) => {
        if (!(e.target as HTMLElement).closest("button")) startTabDrag(e, { id, kind: "panel" }, panel.title, () => A.revealSession(id));
      }}
      onAuxClick={(e) => { if (e.button === 1) { e.preventDefault(); A.closeTab(id); } }}
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      onContextMenu={(e) => { e.preventDefault(); openMenu({ x: e.clientX, y: e.clientY, items: menu }); }}>
      <TabIcon index={index} focused={focused}><IconPanel size={14} /></TabIcon>
      <span class="tab-name"><span class="tab-task">{panel.title}</span></span>
      <button type="button" class="tab-close" aria-label={`Close ${panel.title}`} data-tip="Close panel"
        onClick={(e) => { e.stopPropagation(); A.closeTab(id); }}><IconX size={12} /></button>
    </div>
  );
}

/** The Questions tab, with the number of open questions, the PRs to merge tab (`prs`), with the
 * number waiting, or an add-on's tab. It drags among the groups like any tab (the window remembers
 * where), but doesn't rename or close: its menu hides it (the palette shows it again). */
function PinnedTab({ addon, prs = false, paneId, index, tabsInGroup, active, focused }: {
  addon?: Addon; prs?: boolean; paneId: string; index: number; tabsInGroup: number; active: boolean; focused: boolean;
}) {
  const id = addon ? addonTab(addon.id) : prs ? PRS_TAB : QUESTIONS_TAB;
  const title = addon ? addonTitle(addon) : prs ? "PRs to merge" : "Questions";
  const n = addon ? addonLabels.value[addon.id]?.count ?? 0 : prs ? prTabCount.value : questionTabCount.value;
  const label = !addon && !prs && n > openQuestionCount.value
    ? `Questions, ${openQuestionCount.value} open, ${n - openQuestionCount.value} not delivered`
    : prs ? `PRs to merge, ${n} need attention` : pinnedLabel(title, n, !!addon);
  const menu: MenuItem[] = [
    { label: "Split right", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "right") },
    { label: "Split down", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "bottom") },
    { label: "Zoom group", keys: "Alt+Z", run: () => { A.focusGroup(paneId); A.zoomToggle(); } },
    { label: "Fullscreen", icon: <IconMaximize size={14} />, keys: "Alt+Shift+Z", run: () => A.toggleFullscreen(id) },
    "sep",
    { label: addon ? "Hide" : prs ? "Hide PRs to merge tab" : "Hide Questions tab", keys: "Alt+W",
      run: () => addon ? A.showAddon(addon.id, false) : prs ? A.hidePrsTab() : A.hideQuestionsTab() },
  ];
  if (addon) menu.splice(4, 0, { label: "Reload", icon: <IconRestart size={14} />, run: () =>
    reloadAddonFrame(document.querySelector<HTMLIFrameElement>(`iframe[data-addon-tab="${id}"]`)) });
  return (
    <div class={cx("tab", addon ? "addon-tab" : prs ? "prs-tab" : "questions-tab", active && "active", active && focused && "focused",
      drag.value?.sid === id && "dragging")}
      role="tab" aria-selected={active} aria-label={label} tabIndex={active ? 0 : -1}
      data-tab-sid={id} data-addon={addon?.id} data-tip={label}
      // A press without a drag is a click; screen readers' Activate sends only the click.
      onPointerDown={(e) => startTabDrag(e, { id, kind: addon ? "addon" : prs ? "prs" : "questions" }, title, () => {})}
      onClick={() => A.revealSession(id)}
      onContextMenu={(e) => { e.preventDefault(); openMenu({ x: e.clientX, y: e.clientY, items: menu }); }}>
      <TabIcon index={index} focused={focused}>{addon ? <KitIcon name={addon.icon} /> : <IconPin size={13} />}</TabIcon>
      <span class="tab-name"><span class="tab-task">{title}</span></span>
      {n > 0 && <span class="tab-count" aria-hidden="true">{n}</span>}
    </div>
  );
}

function NoteTab({ note, paneId, index, tabsInGroup, active, focused }: {
  note: NoteInfo; paneId: string; index: number; tabsInGroup: number; active: boolean; focused: boolean;
}) {
  const id = noteTab(note.id);
  const renamingThis = A.renamingNote.value === note.id;
  const menu: MenuItem[] = [
    { label: "Rename", keys: "F2", run: () => A.startNoteRename(note.id) },
    { label: "Split right", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "right") },
    { label: "Split down", disabled: tabsInGroup < 2, run: () => A.splitWithTab(id, "bottom") },
    { label: "Zoom group", keys: "Alt+Z", run: () => { A.focusGroup(paneId); A.zoomToggle(); } },
    { label: "Fullscreen", icon: <IconMaximize size={14} />, keys: "Alt+Shift+Z", run: () => A.toggleFullscreen(id) },
    ...(windowsSupported.value ? [{ label: "Move to window", submenu: moveMenu(id) }] : []),
    { label: "Move to channel", submenu: channelMoveMenu(id) },
    { label: "All notes…", run: () => A.openNotesList() },
    ...(note.triggers !== undefined
      ? [{ label: "Allow triggers", checked: !!note.triggers, run: () => A.setNoteTriggers(note.id, !note.triggers) }]
      : []),
    "sep",
    { label: "Close note", keys: "Alt+W", run: () => A.closeTab(id) },
    { label: "Delete note…", danger: true, run: () => A.deleteNoteAsk(note.id) },
  ];
  const tip = `${note.title} · Note · edited by ${note.updated_by.kind === "human" ? "you" : note.updated_by.name || "an agent"}${note.triggers ? " · triggers allowed" : ""}`;
  return (
    <div class={cx("tab", "note-tab", active && "active", active && focused && "focused", drag.value?.sid === id && "dragging",
      renamingThis && "renaming")}
      role="tab" aria-selected={active} aria-label={note.triggers ? `${note.title}, triggers allowed` : note.title} tabIndex={active ? 0 : -1}
      data-tab-sid={id} data-tip={renamingThis ? undefined : tip}
      onPointerDown={(e) => {
        if (renamingThis || (e.target as HTMLElement).closest("button")) return;
        startTabDrag(e, { id, kind: "note" }, note.title, () => A.revealSession(id));
      }}
      onAuxClick={(e) => { if (e.button === 1) { e.preventDefault(); A.closeTab(id); } }}
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      onDblClick={(e) => { if (!(e.target as HTMLElement).closest("button")) A.startNoteRename(note.id); }}
      onContextMenu={(e) => { e.preventDefault(); openMenu({ x: e.clientX, y: e.clientY, items: menu }); }}>
      <TabIcon index={index} focused={focused}><IconNote size={14} /></TabIcon>
      {renamingThis
        ? (
          <InlineEdit
            fields={[{ value: note.title, label: "Note name", tag: "Note" }]}
            class="tab-edit"
            onCommit={([title], byKey) => {
              A.renamingNote.value = null;
              if (title) A.renameNote(note.id, title);
              if (byKey) document.querySelector<HTMLElement>(`.tab[data-tab-sid="${id}"]`)?.focus();
            }}
            onCancel={(byKey) => {
              if (A.renamingNote.value === note.id) A.renamingNote.value = null;
              if (byKey) document.querySelector<HTMLElement>(`.tab[data-tab-sid="${id}"]`)?.focus();
            }}
          />
        )
        : <span class="tab-name"><span class="tab-task">{note.title}</span></span>}
      {note.triggers && <span class="tab-trig" aria-hidden="true"><IconZap size={10} /></span>}
      {!renamingThis && (
        <button type="button" class="tab-close" aria-label={`Close ${note.title}`} data-tip="Close note (it stays in Notes…)"
          onClick={(e) => { e.stopPropagation(); A.closeTab(id); }}><IconX size={12} /></button>
      )}
    </div>
  );
}

function GroupTab(
  { paneId, s, index, tabsInGroup, active, groupFocused }: {
    paneId: string;
    s: SessionInfo;
    index: number;
    tabsInGroup: number;
    active: boolean;
    groupFocused: boolean;
  },
) {
  const c = channelById.value.get(s.channel_id);
  const label = labelOf(s);
  const r = renaming.value;
  const isRenaming = r?.sid === s.id;
  const dragging = drag.value?.sid === s.id;
  const isUnread = !(active && groupFocused) && !!c && unread.value.has(c.id);

  if (confirmClose.value === s.id) {
    return (
      <div class="tab confirm confirm-close" data-tab-sid={s.id} role="tab">
        <span class="confirm-q">Close {tabText(label)}?</span>
        <button type="button" class="confirm-yes" onClick={() => A.closeTab(s.id, true)}>
          Close <kbd>⏎</kbd>
        </button>
        <button type="button" class="confirm-no" onClick={() => (confirmClose.value = null)}>
          <kbd>Esc</kbd>
        </button>
      </div>
    );
  }

  const home = meta.value.home;
  const onOpenRouter = sessionOnOpenRouter(s);
  const asleep = isAsleep(agentBySession.value.get(s.id), s);
  const cold = isCold(s, cacheNow());
  const dot = s.kind === "shell" ? null : cacheDot(s, cacheNow(), windowPrefs.value?.cache_warn !== false);
  const tip = [
    tabText(label),
    c?.name,
    onOpenRouter ? `${OPENROUTER_BADGE}: billed per token to your OpenRouter key` : null,
    cold ? `Cold: idle ${idleText(idleFor(s, cacheNow()) ?? 0)}, the next turn re-reads the whole conversation at full cost`
      : dot ? `Idle, ${CACHE_DOT_LABEL[dot]}` : null,
    s.kind === "claude" ? `Claude profile: ${profileName(accountProfiles.value, s.account_profile_id)}` : null,
    c ? tildify(c.cwd, home) : null,
    c?.branch ? `⎇ ${c.branch}` : null,
    s.state_detail || STATE_LABEL[s.state],
    s.quiet_waiting ? quietWaitingText(s.quiet_waiting) : null,
  ].filter(Boolean).join(" · ");
  const edit = isRenaming ? r!.fields : null;
  return (
    <div
      class={cx(
        "tab",
        active && "active",
        active && groupFocused && "focused",
        isUnread && "unread",
        dragging && "dragging",
        edit && "renaming",
        "st-" + s.state,
      )}
      role="tab"
      aria-selected={active}
      aria-label={cold ? `${tabText(label)}, prompt cache likely expired`
        : dot ? `${tabText(label)}, ${CACHE_DOT_LABEL[dot]}` : tabText(label)}
      // Its badge's count, for keyboard and screen reader users too (the badge itself isn't focusable).
      aria-description={s.quiet_waiting ? quietWaitingText(s.quiet_waiting) : undefined}
      tabIndex={active ? 0 : -1}
      data-tab-sid={s.id}
      data-tip={tip}
      // The tip (with its waiting count) also shows when the keyboard reaches the tab.
      data-tip-focus={s.quiet_waiting ? "" : undefined}
      onPointerDown={(e) => {
        if (isRenaming || (e.target as HTMLElement).closest("button")) return;
        startTabDrag(e, s, tabText(label), () => A.revealSession(s.id));
      }}
      onAuxClick={(e) => {
        if (e.button === 1) {
          e.preventDefault();
          A.closeTab(s.id);
        }
      }}
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      onDblClick={(e) => {
        if (!(e.target as HTMLElement).closest("button")) A.startRename(s.id);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu({ x: e.clientX, y: e.clientY, items: tabMenu(s, c, paneId, tabsInGroup) });
      }}
    >
      <SessionDot s={s} />
      <TabIcon index={index} focused={groupFocused} size={13}><KindIcon kind={s.kind} size={13} /></TabIcon>
      {edit
        ? (
          <InlineEdit
            fields={[{ value: edit.session, label: "Tab name", tag: "Tab" }]}
            class="tab-edit"
            onCommit={([session], byKey) => A.commitRename(r!, { session }, byKey)}
            onCancel={(byKey) => A.endRename(r!, byKey)}
          />
        )
        : (
          <span class="tab-name">
            <span class="tab-task" data-tab-label={label.text}><span>{label.text}</span></span>
            {!!s.subagents && (
              <span class="tab-subagents" title={`${s.subagents} subagent${s.subagents === 1 ? "" : "s"} running`}>
                +{s.subagents}
              </span>
            )}
          </span>
        )}
      {c?.owns_worktree && (
        <span class="tab-wt" aria-label="Worktree">
          <IconBranch size={12} />
        </span>
      )}
      {onOpenRouter && <span class="tab-or" aria-label={OPENROUTER_BADGE}>OpenRouter</span>}
      {cold && <span class="tab-cold" aria-label="Prompt cache likely expired">cold</span>}
      {asleep && (
        <span class="tab-asleep" data-tip="Asleep: a message sent with wake on, or typing here, wakes it">asleep</span>
      )}
      {/* The channel's permissions are the same on each of its tabs: shown once, on the focused tab.
          Another pane's selected tab keeps its place (hidden), so focusing that pane by clicking
          its close button never moves the button from under the pointer. */}
      {c && active && <PermBadge c={c} hidden={!groupFocused} />}
      {s.queued > 0 && <span class="tab-queued" data-tip={`${s.queued} queued`}>{s.queued}</span>}
      {!!s.quiet_waiting && (
        <span class="tab-quiet" data-tip={quietWaitingText(s.quiet_waiting)} aria-label={quietWaitingText(s.quiet_waiting)}>
          <IconMail size={11} />
          {s.quiet_waiting}
        </span>
      )}
      <button
        type="button"
        class="tab-close"
        aria-label={`Close ${tabText(label)}`}
        data-tip="Close tab"
        data-keys="Alt+W"
        onClick={(e) => {
          e.stopPropagation();
          A.closeTab(s.id);
        }}
      >
        <IconX size={12} />
      </button>
    </div>
  );
}

function ApprovalBanner({ s }: { s: SessionInfo }) {
  const asking = s.state === "asking_question";
  const toPrompt = () => {
    terms.scrollToBottom(s.id);
    terms.focusTerminal(s.id);
  };
  return (
    <div class={cx("approval", asking && "asking")} role="alert">
      <span class="approval-dot" />
      <div class="approval-text">
        <strong>{asking ? "Question" : "Needs approval"}</strong>
        <span class="approval-detail">
          {s.state_detail || (asking ? "The agent is asking something." : "Permission requested.")}
        </span>
      </div>
      <div class="approval-actions">
        {asking
          ? (
            <button type="button" class="btn btn-sm" onClick={toPrompt}>
              Answer in terminal
            </button>
          )
          : (
            <>
              <button
                type="button"
                class="btn btn-sm btn-approve"
                data-tip="Approve"
                data-keys="Alt+A"
                onClick={() => A.approve(s.id, "approve")}
              >
                <IconCheck size={13} /> Approve
              </button>
              <button
                type="button"
                class="btn btn-sm"
                data-tip="Approve and don't ask again for this"
                onClick={() => A.approve(s.id, "approve_always")}
              >
                Always
              </button>
              <button
                type="button"
                class="btn btn-sm btn-deny"
                data-tip="Deny"
                data-keys="Alt+Shift+A"
                onClick={() => A.approve(s.id, "deny")}
              >
                Deny
              </button>
              <button type="button" class="btn btn-sm btn-ghost" onClick={toPrompt}>
                Jump to prompt
              </button>
            </>
          )}
      </div>
    </div>
  );
}

/** Typing is paused after an input interruption. The button is never focused for the user:
 * a fast typist's next Enter or Space must not continue without them reading this. */
function InputPausedBar({ s }: { s: SessionInfo }) {
  return (
    <div class="input-paused-bar" role="alert">
      <span class="exited-dot" />
      <span>Typing is paused: some input may not have reached this terminal. Check the screen first.</span>
      <button type="button" class="link-btn" onClick={() => A.continueInput(s.id)}>
        Continue typing
      </button>
    </div>
  );
}

/** Idle periods (`coldKey`) whose cold bar has been announced in this page. */
const announcedCold = new Set<string>();
const COLD_ANNOUNCEMENT =
  "the prompt cache has likely expired, so the next turn re-reads the whole conversation at full cost.";

/** The agent idled past its prompt cache's lifetime (src/cache.ts). Never takes the keyboard:
 * its buttons don't take focus on press, and the terminal keeps it. Dismissed for this idle
 * period only: it comes back once a later turn goes cold too. */
function CacheBar({ s }: { s: SessionInfo }) {
  const agent = agentBySession.value.get(s.id);
  const key = coldKey(s);
  // Said politely once per idle period (not on every tab switch, never the ticking time),
  // into a live region that exists before the words do, so screen readers hear it.
  const [say, setSay] = useState("");
  useEffect(() => {
    if (announcedCold.has(key)) return;
    const t = setTimeout(() => {
      announcedCold.add(key);
      setSay(`${agent?.name ?? s.name}: ${COLD_ANNOUNCEMENT}`);
    }, 150);
    return () => clearTimeout(t);
  }, [key]);
  // The backend's (it knows the launch: an API key, a CLI cache setting); else from the prefs.
  const ttl = s.cache_ttl_min ?? ttlFor(s, windowPrefs.value?.cache_ttl ?? DEFAULT_CACHE_TTL);
  const keepFocus = (e: MouseEvent) => e.preventDefault();
  return (
    <div class="cache-bar" role="note" aria-label="Prompt cache likely expired">
      <span class="sr-only" role="status" aria-live="polite">{say}</span>
      <span class="cache-dot" aria-hidden="true" />
      <span
        class="cache-text"
        data-tip={ttl !== null
          ? `Muster estimates that the cache lasts ${ttlText(ttl)} after the last turn. Change it in Cache warning settings.`
          : undefined}
      >
        {coldText(s, cacheNow())}
      </span>
      {agent && (
        <button
          type="button"
          class="link-btn"
          data-tip="A new conversation, when the old context isn't needed"
          onMouseDown={keepFocus}
          onClick={() => A.openAgent(agent.name, true)}
        >
          Start fresh
        </button>
      )}
      <button
        type="button"
        class="cache-x"
        aria-label="Dismiss until the next idle period"
        data-tip="Dismiss until the next idle period"
        onMouseDown={keepFocus}
        onClick={() => (coldDismissed.value = addDismissal(coldDismissed.value, coldKey(s)))}
      >
        <IconX size={12} />
      </button>
    </div>
  );
}

/** Announced once per sleep in this page (the agent and since when), again when its prompt cache
 * expires while it sleeps (the wake then costs more), and once per failed wake. */
const announcedAsleep = new Set<string>();

/** A named agent asleep (src/sleep.rs): not exited for good. Typing here or a message wakes it;
 * when its prompt cache has likely expired, the bar says the wake re-reads the whole
 * conversation at full cost, as the cold-cache bar does. Never takes the keyboard: its button
 * doesn't take focus on press, so typing goes on into the terminal (and wakes it). */
function AsleepBar({ s }: { s: SessionInfo }) {
  const agent = agentBySession.value.get(s.id);
  const now = cacheNow();
  // No saved conversation (an idle agent reset forgot it): a wake starts a new one.
  const fresh = agent?.resumable === false;
  const cold = !fresh && wakeCold(s, now);
  const name = agent?.name ?? s.name;
  const failed = agent?.wake_error;
  const key = `${agent?.id}:${agent?.asleep_at ?? 0}:${fresh ? "fresh" : cold ? "cold" : "warm"}:${failed ?? ""}`;
  const [say, setSay] = useState("");
  useEffect(() => {
    if (announcedAsleep.has(key)) return;
    const t = setTimeout(() => {
      announcedAsleep.add(key);
      setSay(failed ? wakeFailedText(name, failed, cold) : asleepText(name, null, cold, now, fresh));
    }, 150);
    return () => clearTimeout(t);
  }, [key]);
  const keepFocus = (e: MouseEvent) => e.preventDefault();
  return (
    <div class={cx("asleep-bar", cold && "cold")} role="note" aria-label="Agent asleep">
      <span class="sr-only" role="status" aria-live="polite">{say}</span>
      <span class="asleep-dot" aria-hidden="true" />
      <span class="asleep-text">
        {failed ? wakeFailedText(name, failed, cold) : asleepText(name, agent?.asleep_at, cold, now, fresh)}
      </span>
      {agent && (
        <button
          type="button"
          class="link-btn"
          data-tip={fresh
            ? "Start it in a new conversation now"
            : cold
            ? "Restart it into its conversation now (it re-reads all of it)"
            : "Restart it into its conversation now"}
          onMouseDown={keepFocus}
          onClick={() => A.wakeAgent(agent)}
        >
          Wake
        </button>
      )}
      {agent && cold && (
        <button
          type="button"
          class="link-btn"
          data-tip="A new conversation, when the old context isn't needed"
          onMouseDown={keepFocus}
          onClick={() => A.openAgent(agent.name, true)}
        >
          Start fresh
        </button>
      )}
    </div>
  );
}

function ExitedBar({ s }: { s: SessionInfo }) {
  return (
    <div class="exited-bar">
      <span class="exited-dot" />
      <span>
        Exited{s.exit_code !== null ? ` (code ${s.exit_code})` : ""}
      </span>
      <span class="sep">·</span>
      <button type="button" class="link-btn" onClick={() => A.restartSession(s.id)}>
        Restart <kbd>⏎</kbd>
      </button>
      <span class="sep">·</span>
      <button type="button" class="link-btn" onClick={() => A.closeTab(s.id, true)}>
        Close
      </button>
    </div>
  );
}

/** Centered terminal picker (keys 1–4). */
export function LaunchButtons(
  { pick, last }: { pick: (k: SessionKind) => void; last: string },
) {
  const opts: { k: SessionKind; icon: preact.ComponentChildren; desc: string; name: string }[] = [
    { k: "claude", icon: <IconSpark size={22} />, desc: "Claude Code agent", name: "Claude" },
    { k: "codex", icon: <IconCodex size={22} />, desc: "Codex CLI agent", name: "Codex" },
    { k: "shell", icon: <IconTerminal size={22} />, desc: "Plain shell", name: "Shell" },
    { k: "antigravity", icon: <IconAntigravity size={22} />, desc: "Antigravity CLI agent", name: "Antigravity" },
  ];
  return (
    <div class="launcher-opts">
      {opts.map((o, i) => (
        <button
          type="button"
          class={cx("launch-btn", o.k === last && "last")}
          onClick={() => pick(o.k)}
        >
          <span class="launch-icon">{o.icon}</span>
          <span class="launch-name">{o.name}</span>
          <span class="launch-desc">{o.desc}</span>
          <kbd class="launch-key">{i + 1}</kbd>
        </button>
      ))}
    </div>
  );
}

function FindBar({ sid }: { sid: number }) {
  const ref = useRef<HTMLInputElement>(null);
  const [q, setQ] = useState("");
  const [res, setRes] = useState<{ i: number; n: number } | null>(null);
  useLayoutEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  useEffect(() => terms.onSearchResults(sid, (i, n) => setRes({ i, n })), [sid]);
  const close = () => {
    terms.searchClear(sid);
    A.findOpen.value = null;
    terms.focusTerminal(sid);
  };
  return (
    <div class="findbar">
      <input
        ref={ref}
        value={q}
        placeholder="Find in terminal"
        spellcheck={false}
        onInput={(e) => {
          const v = (e.target as HTMLInputElement).value;
          setQ(v);
          if (v) terms.searchNext(sid, v);
          else {
            terms.searchClear(sid);
            setRes(null);
          }
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            if (q) terms.searchNext(sid, q, e.shiftKey);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            close();
          }
        }}
      />
      <span class="find-count">
        {q ? (res ? (res.n ? `${res.i + 1}/${res.n}` : "No results") : "") : ""}
      </span>
      <button
        type="button"
        class="strip-btn"
        aria-label="Previous"
        onClick={() => q && terms.searchNext(sid, q, true)}
      >
        <IconChevronDown size={14} class="flip" />
      </button>
      <button type="button" class="strip-btn" aria-label="Next" onClick={() => q && terms.searchNext(sid, q)}>
        <IconChevronDown size={14} />
      </button>
      <button type="button" class="strip-btn" aria-label="Close find" onClick={close}>
        <IconX size={13} />
      </button>
    </div>
  );
}
