// Modal overlays: Jump / command palette, New tab, Rename window, shortcuts sheet, confirm
// dialog, and the agent dialogs (Agents.tsx). Plus toasts.
import { type Addon, addons, addonRevision } from "../addons.ts";
import { iconNames } from "../panels/kit/icons.ts";
import { KitIcon } from "../panels/KitIcon.tsx";
import { rpc } from "../rpc.ts";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import {
  activeChannelId,
  agentBySession,
  agents,
  channelById,
  canTakeOver,
  channels,
  dismissToast,
  hereIds,
  layoutOrder,
  meta,
  myWindow,
  lifecycleChecking,
  overlay,
  panels,
  prefs,
  setPref,
  sessions,
  sessionsByChannel,
  toasts,
  windowById,
  windowId,
  windowOfSession,
  windowPrefs,
  windowChannels,
  windows,
  workspaces,
} from "../state.ts";
import { folderChannel } from "../layout/channels.ts";
import * as A from "../actions.ts";
import { type Command, commands } from "../keys.ts";
import { Kbd, SessionDot, Spinner, StateDot } from "./common.tsx";
import { IconAntigravity, IconBranch, IconCheck, IconCodex, IconFolder, IconNote, IconPanel, IconPlus, IconSpark, IconTerminal, IconTrash, IconX } from "../icons.tsx";
import { noteTab, panelTab } from "../layout/tree.ts";
import { authorName, notes, searchNotes } from "../notes.ts";
import { ago } from "../agents.ts";
import type { CacheTtl, ModelCatalog, NoteInfo } from "../types.ts";
import { CACHE_TTL_MAX, CACHE_TTL_ROWS, DEFAULT_CACHE_TTL, parseTtl, ttlText } from "../cache.ts";
import type { Permissions, ProfileChoice, SessionKind } from "../types.ts";
import { DEFAULT_PERMISSIONS, KIND_LABEL, needsHuman, STATE_LABEL, STATE_PRIORITY } from "../types.ts";
import { PermissionsDialog, PermissionsPanel, PermissionsPill } from "./Permissions.tsx";
import { PillToggle } from "./DialogKit.tsx";
import { AgentDialog, MessageDialog } from "./Agents.tsx";
import { menuClosedAt, menuOpener } from "./Menu.tsx";
import { CommunicationDialog } from "./Communication.tsx";
import { ScheduleDialog, ScheduleSettingsDialog } from "./Schedules.tsx";
import { AccountProfilesDialog, ProfilePill, ProfileUsage } from "./AccountProfiles.tsx";
import { UsageHistoryDialog } from "./UsageHistory.tsx";
import { EndedSessionsDialog } from "./EndedSessions.tsx";
import { BlockedLogDialog } from "./BlockedLog.tsx";
import { UpdateBanner } from "./UpdateBanner.tsx";
import { runningText } from "../updates.ts";
import { agentStatus } from "../agents.ts";
import { FolderInput } from "./FolderInput.tsx";
import { labelOf } from "../layout/Pane.tsx";
import { basename, type JumpCandidate, jumpOrder, rankJump, tabText, windowChoices, windowLabel } from "../model.ts";
import { cx, fuzzy, isMac, tildify } from "../util.ts";

const FOCUSABLE =
  'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [href], summary, [tabindex]:not([tabindex="-1"])';

/** The control that opened the dialog on screen now (see Modal). */
let opener: HTMLElement | null = null;

/** Close the dialog. One opened from an agent's card, the Needs you box or the Needs you rail's
 * header gives focus back to the button that opened it (the dialog does that as it goes); any
 * other goes back to the terminal. */
function close() {
  const el = opener;
  overlay.value = null;
  if (!el?.isConnected || !el.closest(".agent-card, .needs-you, .a-head")) return A.focusActiveTerminalSoon();
  // After the dialog has left the page (focus fell out of it).
  requestAnimationFrame(() => {
    const at = document.activeElement;
    if (el.isConnected && !overlay.value && (!at || at === document.body)) el.focus();
  });
}

function Modal(
  { children, class: c, onClose = close, label, describedBy }: {
    children: ComponentChildren;
    class?: string;
    onClose?: () => void;
    label: string;
    /** Id of the text screen readers announce with the name (a confirm's question). */
    describedBy?: string;
  },
) {
  const ref = useRef<HTMLDivElement>(null);
  // Who opened it, taken at its first render (by its first effect a field inside it may have
  // taken focus already): `close` gives focus back to a button of an agent's card or Needs you.
  const [first] = useState(() => {
    const at = document.activeElement as HTMLElement | null;
    // Opened from a menu item: the menu is going (or just went), so whoever opened the menu.
    const fromMenu = at?.closest(".menu") || ((!at || at === document.body) && Date.now() - menuClosedAt < 1000);
    return fromMenu ? menuOpener : at;
  });
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    opener = first;
    // Tab stops only: an element taken out of the Tab order (tabindex="-1", like the options of
    // a roving listbox) is skipped, unless focus is on it now (Tab then moves on from there).
    const focusables = () =>
      [...(ref.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? [])].filter((el) =>
        el === document.activeElement || (el.tabIndex >= 0 && el.offsetParent !== null)
      );
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented) {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        return;
      }
      // Trap Tab inside the dialog (fields that use Tab themselves prevent it first).
      if (e.key === "Tab" && !e.defaultPrevented && !e.ctrlKey && !e.altKey && !e.metaKey) {
        const list = focusables();
        if (!list.length) {
          e.preventDefault();
          ref.current?.focus();
          return;
        }
        const i = list.indexOf(document.activeElement as HTMLElement);
        const next = e.shiftKey
          ? (i <= 0 ? list.length - 1 : i - 1)
          : (i < 0 || i === list.length - 1 ? 0 : i + 1);
        e.preventDefault();
        list[next].focus();
      }
    };
    // Focus can't leave the dialog for the terminal (or anything else) behind it; menus opened
    // from the dialog are fine.
    const focusIn = (e: FocusEvent) => {
      const t = e.target as HTMLElement | null;
      if (!ref.current || !t || ref.current.contains(t) || t.closest?.(".menu")) return;
      (focusables()[0] ?? ref.current).focus();
    };
    addEventListener("keydown", key);
    document.addEventListener("focusin", focusIn);
    // Dialogs without an autofocused field still take focus off the terminal behind them.
    if (ref.current && !ref.current.contains(document.activeElement)) ref.current.focus();
    return () => {
      removeEventListener("keydown", key);
      document.removeEventListener("focusin", focusIn);
      if (opener === first) opener = null;
      if (document.activeElement === document.body && prev?.isConnected && !overlay.value) prev.focus();
    };
  }, []);
  return (
    <div
      class="modal-backdrop"
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        ref={ref}
        class={cx("modal", c)}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        aria-describedby={describedBy}
        tabIndex={-1}
      >
        {children}
      </div>
    </div>
  );
}

export function Overlays() {
  // A confirmed Restart or Shut down keeps its dialog until it is refused or under way, whatever
  // else asked for the screen meanwhile.
  const checking = lifecycleChecking.value;
  if (checking) return <Lifecycle restart={checking === "restart"} />;
  const o = overlay.value;
  if (!o) return null;
  switch (o.kind) {
    case "account_profiles":
      return <AccountProfilesDialog Modal={Modal} close={close} account={o.account} />;
    case "usage_history":
      return <UsageHistoryDialog Modal={Modal} close={close} />;
    case "jump":
      return <Jump key={o.initial} initial={o.initial} />;
    case "new_tab":
      return <NewTab worktree={o.worktree} cwd={o.cwd} />;
    case "rename_window":
      return <RenameWindow />;
    case "notes":
      return <NotesDialog />;
    case "ended_sessions":
      return <EndedSessionsDialog Modal={Modal} />;
    case "blocked":
      return <BlockedLogDialog Modal={Modal} close={close} />;
    case "shell":
      return <ShellDialog />;
    case "codex_model":
      return <CodexModelDialog />;
    case "addons":
      return <AddonSettingsDialog />;
    case "cache_settings":
      return <CacheSettingsDialog />;
    case "auto_reset":
      return <AutoResetDialog />;
    case "shutdown":
      return <Lifecycle restart={false} />;
    case "restart":
      return <Lifecycle restart />;
    case "shortcuts":
      return <Shortcuts />;
    case "confirm":
      return <Confirm {...o} key={o.key} />;
    case "permissions":
      return <PermissionsDialog key={o.channelId} channelId={o.channelId} Modal={Modal} close={close} />;
    case "agent":
      return (
        <AgentDialog
          key={o.name ?? "new:" + (o.template ?? "")}
          name={o.name}
          tab={o.tab}
          template={o.template}
          focus={o.focus}
          Modal={Modal}
          close={close}
        />
      );
    case "agent_message":
      return <MessageDialog key={o.id} id={o.id} Modal={Modal} close={close} />;
    case "communication":
      return <CommunicationDialog Modal={Modal} close={close} />;
    case "schedule":
      return <ScheduleDialog key={o.id ?? "new"} id={o.id} agent={o.agent} keep={o.draft} Modal={Modal} close={close} />;
    case "schedule_settings": {
      // Opened from the schedule dialog: closing goes back to it, draft and all.
      const back = o.back;
      return <ScheduleSettingsDialog Modal={Modal} close={back ? () => (overlay.value = back) : close} back={!!back} />;
    }
  }
}

// ---------------- Jump / command palette ----------------

interface Entry extends JumpCandidate {
  sub?: string;
  icon: ComponentChildren;
  right?: ComponentChildren;
  run: () => void;
}

function Highlight({ text, hits }: { text: string; hits: number[] }) {
  if (!hits.length) return <>{text}</>;
  const set = new Set(hits);
  const out: ComponentChildren[] = [];
  let buf = "";
  let on = false;
  for (let i = 0; i < text.length; i++) {
    const h = set.has(i);
    if (h !== on && buf) {
      out.push(on ? <mark>{buf}</mark> : buf);
      buf = "";
    }
    on = h;
    buf += text[i];
  }
  if (buf) out.push(on ? <mark>{buf}</mark> : buf);
  return <>{out}</>;
}

function runCommand(c: Command) {
  overlay.value = null;
  c.run();
  if (!overlay.value && !A.findOpen.value) A.focusActiveTerminalSoon();
}

function commandEntries(): Entry[] {
  const out: Entry[] = [];
  for (const c of commands) {
    if (c.hidden) continue;
    if (c.enabled && !c.enabled()) continue;
    out.push({
      key: "cmd:" + c.id,
      label: c.title,
      hay: c.title,
      needs: false,
      sub: c.group,
      icon: <span class="cmd-icon">›</span>,
      right: c.keys?.[0] ? <Kbd k={c.keys[0]} /> : null,
      run: () => runCommand(c),
    });
  }
  for (const w of windowChoices(windows.value, windowId.value, canTakeOver.value)) {
    if (w.mine || windowId.value === null) continue;
    out.push({
      key: `window:${w.id}`,
      label: `Switch to ${w.label}`,
      hay: `Switch to ${w.label}`,
      needs: false,
      sub: "Window",
      icon: <span class="cmd-icon">›</span>,
      right: <span class="sw-sub">{w.note}</span>,
      run: () => {
        overlay.value = null;
        void A.switchToWindow(w.id);
      },
    });
  }
  for (const a of addons.value) out.push({ key: `addon:${a.id}`, label: `Show ${a.name}`, hay: `Show ${a.name}`,
    needs: false, sub: "Add-on tabs", icon: <KitIcon name={a.icon} />, run: () => { overlay.value = null; A.showAddon(a.id); } });
  return out;
}

/** Notes whose text holds `query`, by id, with the matching line. The daemon searches
 * (`note.search`: the UI only has the notes' summaries); a newer query's answer replaces an
 * older one, never the other way round. */
function useNoteHits(query: string): ReadonlyMap<number, string> {
  const [hits, setHits] = useState<ReadonlyMap<number, string>>(new Map());
  const seq = useRef(0);
  useEffect(() => {
    const mine = ++seq.current;
    if (query.trim().length < 2) {
      setHits(new Map());
      return;
    }
    const t = setTimeout(() => {
      searchNotes(query).then((list) => {
        if (seq.current === mine) setHits(new Map(list.map((h) => [h.id, h.line])));
      });
    }, 120);
    return () => clearTimeout(t);
  }, [query, notes.value]);
  return hits;
}

/** Where a note is, for Jump and the notes list. */
function noteWhere(n: NoteInfo, here: Set<number>): string {
  if (here.has(noteTab(n.id))) return "open here";
  const w = n.window_id !== null ? windowById.value.get(n.window_id) : undefined;
  return w ? `in ${windowLabel(w)}` : "closed";
}

/** Every note, matched by its title and its text. */
function noteEntries(hits: ReadonlyMap<number, string>, here: Set<number>): Entry[] {
  const out: Entry[] = [];
  for (const n of notes.value.values()) {
    const line = hits.get(n.id) ?? null;
    const where = noteWhere(n, here);
    out.push({
      key: "n:" + n.id,
      label: n.title,
      hay: `${n.title} note ${line ?? ""}`,
      needs: false,
      here: where === "open here",
      boost: 1,
      sub: line ? `“${line}”` : `note · ${where}`,
      icon: <IconNote size={14} />,
      right: <span class="sw-detail">{line ? where : `${authorName(n.updated_by)} · ${ago(n.updated_at, Date.now())}`}</span>,
      run: () => {
        overlay.value = null;
        A.gotoNote(n.id);
      },
    });
  }
  return out;
}

/** Every tab (session) of every window, and folders for a new tab. */
function jumpEntries(hits: ReadonlyMap<number, string> = new Map()): Entry[] {
  const out: Entry[] = [];
  const home = meta.value.home;
  const here = hereIds.value;
  const winName = (id: number | null) => {
    const w = id !== null ? windowById.value.get(id) : undefined;
    return w ? windowLabel(w) : "no window";
  };
  // A named agent's session is listed once, as the agent (below).
  const live = [...sessions.value.values()].filter((s) => {
    const c = channelById.value.get(s.channel_id);
    return !!c && !c.archived && !agentBySession.value.has(s.id);
  });
  for (const s of jumpOrder(live, layoutOrder.value, windowOfSession)) {
    const c = channelById.value.get(s.channel_id)!;
    const label = tabText(labelOf(s));
    const isHere = here.has(s.id);
    const folder = tildify(c.cwd, home);
    out.push({
      key: "s:" + s.id,
      label,
      hay: `${label} ${c.name} ${basename(c.cwd)} ${c.branch ?? ""} ${KIND_LABEL[s.kind]}`,
      needs: needsHuman(s.state),
      pri: STATE_PRIORITY.indexOf(s.state),
      since: s.state_since,
      here: isHere,
      boost: 2,
      sub: isHere ? `${c.name} · ${folder}` : `${winName(windowOfSession(s))} · ${c.name} · ${folder}`,
      icon: <SessionDot s={s} />,
      right: <span class="sw-detail">{s.state_detail || STATE_LABEL[s.state]}</span>,
      run: () => {
        overlay.value = null;
        A.gotoSession(s.id);
      },
    });
  }
  // Agent panels in every window: choosing one shows it, pulling it here from another window.
  for (const p of panels.value.values()) {
    const c = channelById.value.get(p.channel_id);
    if (!c || c.archived || p.closed) continue;
    const isHere = here.has(panelTab(p.id));
    const folder = tildify(c.cwd, home);
    out.push({
      key: "p:" + p.id,
      label: p.title,
      hay: `${p.title} panel ${basename(c.cwd)} ${c.branch ?? ""}`,
      needs: false,
      here: isHere,
      boost: 1,
      sub: isHere ? `panel · ${folder}` : `${winName(p.window_id)} · panel · ${folder}`,
      icon: <IconPanel size={14} />,
      right: <span class="sw-detail">panel</span>,
      run: () => {
        overlay.value = null;
        A.gotoPanel(p.id);
      },
    });
  }
  out.push(...noteEntries(hits, here));
  // Every named agent, stopped ones too: choosing one starts it and pulls its tab here.
  for (const a of agents.value) {
    const s = a.session_id !== null ? sessions.value.get(a.session_id) : undefined;
    const st = agentStatus(a, s);
    const isHere = !!s && here.has(s.id);
    out.push({
      key: "a:" + a.id,
      label: a.name,
      hay: `${a.name} agent ${KIND_LABEL[a.kind]}`,
      needs: !!s && needsHuman(s.state),
      pri: s ? STATE_PRIORITY.indexOf(s.state) : STATE_PRIORITY.length,
      since: st.since ?? 0,
      here: isHere,
      boost: 1,
      sub: `agent · ${KIND_LABEL[a.kind]}${
        s && !isHere && st.live ? ` · ${winName(windowOfSession(s))}` : ""
      }`,
      icon: s && st.live ? <SessionDot s={s} /> : <StateDot state={st.state} />,
      right: <span class="sw-detail">{st.live ? s?.state_detail || st.label : "start"}</span>,
      run: () => {
        overlay.value = null;
        A.openAgent(a.name);
      },
    });
  }
  const folders = [...prefs.value.recentFolders];
  for (const w of workspaces.value) if (!folders.includes(w.path)) folders.push(w.path);
  for (const f of folders) {
    const name = basename(f);
    out.push({
      key: "f:" + f,
      label: name,
      hay: `${name} ${f}`,
      needs: false,
      boost: -3,
      sub: `New tab in ${tildify(f, home)}`,
      icon: <IconFolder size={14} />,
      right: <span class="sw-detail">new tab</span>,
      run: () => {
        overlay.value = null;
        A.createTab({ path: f, agent: A.lastKind(), worktree: false })
          .catch((e) => A.fail("Couldn't open a tab")(e)).catch(() => {});
      },
    });
  }
  return out;
}

function Jump({ initial }: { initial: string }) {
  const [q, setQ] = useState(initial);
  const [sel, setSel] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const cmdMode = q.startsWith(">");
  const noteHits = useNoteHits(cmdMode ? "" : q);

  useLayoutEffect(() => {
    const el = inputRef.current!;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, []);

  const entries = useMemo((): { e: Entry; hits: number[] }[] => {
    if (cmdMode) {
      const query = q.slice(1).trim();
      const list = commandEntries();
      if (!query) return list.map((e) => ({ e, hits: [] }));
      return list
        .map((e) => {
          const hits: number[] = [];
          const s = fuzzy(query, e.hay, hits);
          return s === null ? null : { e, hits, s };
        })
        .filter((x): x is { e: Entry; hits: number[]; s: number } => !!x)
        .sort((a, b) => b.s - a.s);
    }
    const query = q.trim();
    const items = jumpEntries(noteHits);
    const ranked = rankJump(items, query, prefs.value.recent).map((r) => ({ e: r.item, hits: r.hits }));
    // Commands also match plain queries, always after everything else.
    if (!query) return ranked;
    const cmds = rankJump(commandEntries(), query, [], 10).map((r) => ({ e: r.item, hits: r.hits }));
    return [...ranked, ...cmds];
    // Live: states and tabs change while Jump is open.
  }, [q, noteHits, sessions.value, panels.value, notes.value, channels.value, windows.value, layoutOrder.value, agents.value]);

  useEffect(() => setSel(0), [q]);
  useEffect(() => {
    listRef.current?.querySelector(".sw-item.sel")?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const onKey = (e: KeyboardEvent) => {
    const n = Math.max(1, entries.length);
    if (e.key === "ArrowDown" || (e.key === "n" && e.ctrlKey) || (e.key === "Tab" && !e.shiftKey)) {
      e.preventDefault();
      setSel((sel + 1) % n);
    } else if (e.key === "ArrowUp" || (e.key === "p" && e.ctrlKey) || (e.key === "Tab" && e.shiftKey)) {
      e.preventDefault();
      setSel((sel - 1 + n) % n);
    } else if (e.key === "Enter") {
      e.preventDefault();
      entries[sel]?.e.run();
    }
  };

  return (
    <Modal class="switcher" label={cmdMode ? "Command palette" : "Jump"}>
      <div class="sw-input-row">
        {cmdMode ? <span class="sw-mode">Commands</span> : <SearchGlyph />}
        <input
          ref={inputRef}
          class="sw-input"
          value={q}
          placeholder={cmdMode
            ? "Type a command…"
            : "Jump to a tab, agent or folder, in any window…   (> for commands)"}
          spellcheck={false}
          aria-label={cmdMode ? "Command" : "Jump to"}
          onInput={(e) => setQ((e.target as HTMLInputElement).value)}
          onKeyDown={onKey}
        />
      </div>
      <div class="sw-list" ref={listRef} role="listbox">
        {entries.length === 0 && <div class="sw-empty">No matches</div>}
        {entries.map(({ e, hits }, i) => (
          <div
            key={e.key}
            role="option"
            aria-selected={i === sel}
            class={cx("sw-item", i === sel && "sel", e.needs && "needs")}
            onMouseMove={() => i !== sel && setSel(i)}
            onClick={() => e.run()}
          >
            <span class="sw-icon">{e.icon}</span>
            <span class="sw-label">
              <Highlight text={e.label} hits={hits} />
            </span>
            {e.sub && <span class="sw-sub">{e.sub}</span>}
            <span class="sw-right">{e.right}</span>
          </div>
        ))}
      </div>
      <div class="sw-foot">
        <span>
          <kbd>↑</kbd>
          <kbd>↓</kbd> navigate
        </span>
        <span>
          <kbd>⏎</kbd> open
        </span>
        <span>
          <kbd>esc</kbd> close
        </span>
        {!cmdMode && (
          <span>
            <kbd>&gt;</kbd> commands
          </span>
        )}
        {!cmdMode && myWindow.value && (
          <span class="sw-foot-note">
            {prefs.value.jumpRaises ? "Tabs elsewhere: focus their window" : "Tabs elsewhere move here"}
          </span>
        )}
      </div>
    </Modal>
  );
}

function SearchGlyph() {
  return (
    <span class="sw-mode-icon">
      <svg
        width="15"
        height="15"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
      >
        <circle cx="11" cy="11" r="6.5" />
        <path d="m20 20-4.2-4.2" />
      </svg>
    </span>
  );
}

// ---------------- new tab ----------------

const AGENTS: { k: SessionKind; label: string; icon: ComponentChildren }[] = [
  { k: "claude", label: "Claude", icon: <IconSpark size={14} /> },
  { k: "codex", label: "Codex", icon: <IconCodex size={14} /> },
  { k: "shell", label: "Shell", icon: <IconTerminal size={14} /> },
  { k: "antigravity", label: "Antigravity", icon: <IconAntigravity size={14} /> },
];

function NewTab({ worktree: wtInit, cwd }: { worktree?: boolean; cwd?: string }) {
  const home = meta.value.home;
  const [folder, setFolder] = useState(tildify(cwd ?? A.defaultFolder(), home));
  const [agent, setAgent] = useState<SessionKind | "none">(A.lastKind());
  const [profile, setProfile] = useState<ProfileChoice | undefined>("default");
  const [worktree, setWorktree] = useState(!!wtInit);
  const [base, setBase] = useState("");
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [permissions, setPermissions] = useState<Permissions>({ ...DEFAULT_PERMISSIONS });
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [permsOpen, setPermsOpen] = useState(false);
  const [usage, setUsage] = useState(false);
  const folderRef = useRef<HTMLInputElement>(null);
  const profileRef = useRef<HTMLSelectElement>(null);
  const id = useId();

  const expand = (p: string) => (home ? p.trim().replace(/^~(?=\/|$)/, home) : p.trim()).replace(/\/+$/, "");
  const known = workspaces.value.find((w) => w.path.replace(/\/+$/, "") === expand(folder));
  const notGit = !!known && !known.is_git;
  const wt = worktree && !notGit;
  const recents = prefs.value.recentFolders.filter((f) => f !== expand(folder)).slice(0, 5);
  const canCreate = !!folder.trim() && !busy;
  // Mirrors A.createTab: a channel already in this folder gets the new tab instead.
  const join = {
    name, permissions, prefer: activeChannelId.value,
    live: (id: number) => !!sessionsByChannel.value.get(id)?.length,
  };
  const inFolder = !(worktree && !notGit) && known;
  const joins = inFolder ? folderChannel(windowChannels.value, known.path, join) : undefined;
  const differs = inFolder && !joins
    ? folderChannel(windowChannels.value, known.path, { ...join, anyPermissions: true }) : undefined;
  const separately = notGit ? "Give it a different name for a separate channel."
    : "Give it a different name, or turn on Worktree, for a separate channel.";

  const create = async () => {
    if (!canCreate) return;
    setBusy(true);
    setErr(null);
    try {
      await A.createTab({
        path: folder.trim(),
        workspace_id: known?.id,
        name: name.trim() || undefined,
        worktree: worktree && !notGit,
        base: worktree ? base.trim() || undefined : undefined,
        agent,
        account_profile: agent === "claude" ? profile : undefined,
        prompt: agent !== "none" && agent !== "shell" ? prompt.trim() || undefined : undefined,
        permissions,
      });
      overlay.value = null;
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <Modal class="dialog dialog-scroll dlg-calm new-channel-dlg" label="New channel" describedBy={`${id}-about`}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          create();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            create();
          }
        }}
      >
        <div class="dlg-head">
          <h2>New channel</h2>
          <span id={`${id}-about`} class="sr-only">A project folder with its own tabs and tiled workspace.</span>
        </div>
        <div class="dlg-body">
          <div class="hero-field">
            <FolderInput value={folder} onChange={setFolder} autoFocus inputRef={folderRef} />
            {recents.length > 0 && (
              <span class="recent-folders" role="group" aria-label="Recent folders">
                {recents.map((f) => (
                  <button
                    type="button"
                    key={f}
                    class="recent-folder"
                    data-tip={tildify(f, home)}
                    aria-label={tildify(f, home)}
                    onClick={() => {
                      setFolder(tildify(f, home));
                      folderRef.current?.focus();
                    }}
                  >
                    <IconFolder size={12} /> {basename(f)}
                  </button>
                ))}
              </span>
            )}
          </div>
          <div class="kind-row">
            <div class="seg seg-kind" role="radiogroup" aria-label="Start with">
              {AGENTS.map((a) => (
                <button
                  type="button"
                  role="radio"
                  aria-checked={agent === a.k}
                  class={cx("seg-btn", agent === a.k && "on")}
                  onClick={() => setAgent(a.k)}
                >
                  {a.icon} {a.label}
                </button>
              ))}
              <button type="button" role="radio" aria-checked={agent === "none"}
                class={cx("seg-btn", agent === "none" && "on")} onClick={() => setAgent("none")}>
                Empty
              </button>
            </div>
            <input
              class="pill pill-input"
              value={name}
              placeholder="Name (optional)"
              aria-label="Name (optional)"
              data-tip="Blank: the project folder's name"
              spellcheck={false}
              onInput={(e) => setName((e.target as HTMLInputElement).value)}
            />
          </div>
          {(agent !== "none" && agent !== "shell") && (
            <textarea
              class="quiet-input prompt-input"
              rows={3}
              value={prompt}
              aria-label="First prompt (optional)"
              placeholder="What should the agent do? (optional)"
              onInput={(e) => setPrompt((e.target as HTMLTextAreaElement).value)}
            />
          )}
          <div class="pills" role="group" aria-label="Channel options">
            <PillToggle
              icon={<IconBranch size={13} />}
              label="Worktree"
              on={wt}
              disabled={notGit}
              tip={notGit ? "This folder isn't a git repository" : "An isolated checkout on its own branch"}
              describedBy={`${id}-wt`}
              onChange={setWorktree}
            />
            {notGit && <span class="pill-note">Not a git repository</span>}
            {wt && (
              <input
                class="pill pill-input"
                value={base}
                placeholder="from current HEAD"
                aria-label="Base branch (optional)"
                spellcheck={false}
                onInput={(e) => setBase((e.target as HTMLInputElement).value)}
              />
            )}
            {agent === "claude" && (
              <ProfilePill value={profile} onChange={setProfile} selectRef={profileRef} usage={usage} onUsage={setUsage} />
            )}
            <PermissionsPill value={permissions} open={permsOpen} onToggle={setPermsOpen} controls={`${id}-perms`} />
          </div>
          <span id={`${id}-wt`} class="sr-only">
            {notGit ? "This folder isn't a git repository." : "An isolated checkout on its own branch."}
          </span>
          {agent === "claude" && (
            <ProfileUsage
              value={profile}
              table={usage}
              onUse={(choice) => {
                setProfile(choice);
                // The button is about to disappear; keep focus on the choice it made.
                profileRef.current?.focus();
              }}
            />
          )}
          {permsOpen && <PermissionsPanel id={`${id}-perms`} value={permissions} onChange={setPermissions} />}
          {joins && (
            <div class="dlg-note" role="status">
              {agent === "none" ? `Opens the “${joins.name}” channel, which already uses this folder.`
                : `Opens as a new tab in the “${joins.name}” channel, which already uses this folder.`}{" "}
              {separately}
            </div>
          )}
          {differs && (
            <div class="dlg-note" role="status">
              Creates a separate channel: the “{differs.name}” channel in this folder has different
              permissions. Match them under Permissions to add a tab there instead.
            </div>
          )}
          {err && <div class="form-error">{err}</div>}
        </div>
        <div class="dlg-foot">
          <span class="muted dlg-foot-hint">
            <Kbd k="Ctrl+Enter" /> create
          </span>
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={!canCreate}>
            {busy ? <Spinner size={12} /> : wt ? <IconBranch size={13} /> : null} {!joins ? "Create channel" : agent === "none" ? "Open channel" : "Add tab"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

// ---------------- rename window ----------------

// ---------------- notes list ----------------

/** "Notes…": every note, open or closed, newest first. Enter opens one here, Shift+Delete asks to
 * delete it, Ctrl+Enter makes a new note (named by the filter text, if any). */
function NotesDialog() {
  // Opened from the sidebar's Notes row: Esc goes back there, not to the terminal, so arrow keys
  // keep moving through the sidebar. Opening a note still focuses its editor.
  const [opener] = useState(() => {
    const el = document.activeElement as HTMLElement | null;
    return el?.closest(".channels-panel") ? el : null;
  });
  const cancel = opener ? () => { overlay.value = null; opener.focus(); } : undefined;
  const [q, setQ] = useState("");
  const [sel, setSel] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => inputRef.current?.focus(), []);
  const here = hereIds.value;
  const now = Date.now();
  const hits = useNoteHits(q);
  const rows = useMemo(() => {
    const query = q.trim();
    const all = [...notes.value.values()].sort((a, b) => b.updated_at - a.updated_at || b.id - a.id);
    if (!query) return all.map((n) => ({ n, line: null as string | null }));
    return all.map((n) => ({ n, line: hits.get(n.id) ?? null }))
      .filter(({ n, line }) => line !== null || fuzzy(query, n.title) !== null);
  }, [q, hits, notes.value]);
  const optionId = (id: number) => `note-opt-${id}`;
  useEffect(() => setSel((s) => Math.min(s, Math.max(0, rows.length - 1))), [rows.length]);
  useEffect(() => {
    listRef.current?.querySelector(".sw-item.sel")?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const open = (n: NoteInfo) => {
    overlay.value = null;
    A.gotoNote(n.id);
  };
  const create = () => {
    const title = q.trim();
    overlay.value = null;
    A.newNote(undefined, title);
  };
  const remove = (n: NoteInfo) => A.deleteNoteAsk(n.id, () => (overlay.value = { kind: "notes" }));

  const onKey = (e: KeyboardEvent) => {
    const n = Math.max(1, rows.length);
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      create();
    } else if (e.key === "ArrowDown" || (e.key === "n" && e.ctrlKey)) {
      e.preventDefault();
      setSel((sel + 1) % n);
    } else if (e.key === "ArrowUp" || (e.key === "p" && e.ctrlKey)) {
      e.preventDefault();
      setSel((sel - 1 + n) % n);
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (rows[sel]) open(rows[sel].n);
    } else if (e.key === "Delete" && e.shiftKey && rows[sel]) {
      e.preventDefault();
      remove(rows[sel].n);
    }
  };

  return (
    <Modal class="switcher notes-list" label="Notes" onClose={cancel}>
      <div class="sw-input-row">
        <span class="sw-mode">Notes</span>
        <input
          ref={inputRef}
          class="sw-input"
          value={q}
          placeholder="Find a note by its name or its text…"
          spellcheck={false}
          aria-label="Find a note"
          role="combobox"
          aria-expanded="true"
          aria-autocomplete="list"
          aria-controls="notes-listbox"
          aria-activedescendant={rows[sel] ? optionId(rows[sel].n.id) : undefined}
          onInput={(e) => setQ((e.target as HTMLInputElement).value)}
          onKeyDown={onKey}
        />
        <button type="button" class="btn btn-sm notes-new" onClick={create} data-tip="New note" data-keys="Ctrl+Enter">
          <IconPlus size={13} /> New note
        </button>
      </div>
      <div class="sw-list" ref={listRef} role="listbox" id="notes-listbox" aria-label="Notes">
        {rows.length === 0 && (
          <div class="sw-empty">
            {notes.value.size === 0
              ? "No notes yet. A note is plain text you and your agents share: they read it and add to it."
              : "No matches"}
          </div>
        )}
        {rows.map(({ n, line }, i) => (
          <div
            key={n.id}
            id={optionId(n.id)}
            role="option"
            aria-selected={i === sel}
            aria-label={`${n.title}, ${line ? `matches “${line}”` : n.preview || "empty"}, ${noteWhere(n, here)}, edited by ${authorName(n.updated_by)}, ${ago(n.updated_at, now) === "now" ? "just now" : `${ago(n.updated_at, now)} ago`}`}
            class={cx("sw-item", "note-row", i === sel && "sel")}
            onMouseMove={() => i !== sel && setSel(i)}
            onClick={(e) => {
              if (!(e.target as HTMLElement).closest("button")) open(n);
            }}
          >
            <span class="sw-icon"><IconNote size={14} /></span>
            <span class="sw-label">{n.title}</span>
            <span class="sw-sub">
              {line ? `“${line}”` : (n.preview.slice(0, 80) || "empty")}
            </span>
            <span class="sw-right">
              <span class="sw-detail">{noteWhere(n, here)} · {authorName(n.updated_by)} · {ago(n.updated_at, now)}</span>
              <button
                type="button"
                class="ap-icon-btn note-del"
                tabIndex={-1}
                aria-label={`Delete ${n.title} (Shift+Delete)`}
                data-tip="Delete note…"
                data-keys="Shift+Delete"
                onClick={() => remove(n)}
              >
                <IconTrash size={13} />
              </button>
            </span>
          </div>
        ))}
      </div>
      <div class="sw-foot">
        <span><kbd>⏎</kbd> open here</span>
        <span><kbd>Ctrl</kbd><kbd>⏎</kbd> new note</span>
        <span><kbd>Shift</kbd><kbd>Del</kbd> delete</span>
        <span><kbd>esc</kbd> close</span>
        <span class="sw-foot-note">Closing a note's tab keeps the note</span>
      </div>
    </Modal>
  );
}

function RenameWindow() {
  const w = myWindow.value;
  const [name, setName] = useState(w?.name ?? "");
  const ref = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  if (!w) return null;
  return (
    <Modal class="dialog dlg-calm confirm-dlg" label="Rename window">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          A.renameWindow(name);
          close();
        }}
      >
        <div class="dlg-head">
          <h2>Rename window</h2>
          <span class="muted">
            The title becomes <code>muster · {name.trim() || w.name}</code>, which window managers can match.
          </span>
        </div>
        <div class="dlg-body">
          <label class="field">
            <span class="field-label">Name</span>
            <input
              ref={ref}
              value={name}
              spellcheck={false}
              onInput={(e) => setName((e.target as HTMLInputElement).value)}
            />
          </label>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={!name.trim()}>Rename</button>
        </div>
      </form>
    </Modal>
  );
}

function ShellDialog() {
  const configured = windowPrefs.value?.shell ?? "";
  const [shell, setShell] = useState(configured);
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  const save = async (value: string) => {
    setBusy(true);
    const saved = await A.setShell(value);
    // Dismissed meanwhile (Esc, Cancel): leave whatever is open now alone.
    if (overlay.value?.kind !== "shell") return;
    if (saved) close();
    else setBusy(false);
  };
  const login = meta.value.login_shell || "your login shell";
  return (
    <Modal class="dialog dlg-calm confirm-dlg" label="Shell for new terminals">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          save(shell);
        }}
      >
        <div class="dlg-head">
          <h2>Shell for new terminals</h2>
          <span class="muted">
            New shell tabs and restarted ones use it. Leave it empty to use your login shell, <code>{login}</code>.
          </span>
        </div>
        <div class="dlg-body">
          <label class="field">
            <span class="field-label">Shell</span>
            <input
              ref={ref}
              value={shell}
              placeholder={login}
              spellcheck={false}
              onInput={(e) => setShell((e.target as HTMLInputElement).value)}
            />
          </label>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={busy || shell.trim() === configured}>
            {shell.trim() ? "Use this shell" : "Use login shell"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** "Codex model for new tabs…": a model slug typed or picked from the agent dialog's list. */
function CodexModelDialog() {
  const configured = prefs.value.codexModel.trim();
  const [model, setModel] = useState(configured);
  const [listed, setListed] = useState<string[]>([]);
  const ref = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  useEffect(() => {
    // Suggestions only: daemons without `agent.models` leave the field free text.
    rpc.call<ModelCatalog>("agent.models").then((c) => setListed(c.codex.models.map((m) => m.id)), () => {});
  }, []);
  return (
    <Modal class="dialog dlg-calm confirm-dlg" label="Codex model for new tabs">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          setPref("codexModel", model.trim());
          close();
        }}
      >
        <div class="dlg-head">
          <h2>Codex model for new tabs</h2>
          <span class="muted">
            New Codex tabs start with <code>--model {model.trim() || "…"}</code> and keep it when restarted. Named
            agents use the model set on the agent. Leave it empty for Codex's own default.
          </span>
        </div>
        <div class="dlg-body">
          <label class="field">
            <span class="field-label">Model</span>
            <input
              ref={ref}
              value={model}
              list="codex-model-list"
              placeholder="gpt-6.3-astra"
              spellcheck={false}
              autocomplete="off"
              onInput={(e) => setModel((e.target as HTMLInputElement).value)}
            />
            <datalist id="codex-model-list">
              {listed.map((id) => <option key={id} value={id} />)}
            </datalist>
          </label>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={model.trim() === configured || /\s/.test(model.trim())}>
            {model.trim() ? "Use this model" : "Use Codex default"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** A snapshot of the registry; a concurrent edit must be reopened before saving. */
function AddonSettingsDialog() {
  const blank = (): Addon => ({ id: "", name: "", url: "", icon: "globe", agents: [] });
  const [loaded] = useState(() => ({ addons: addons.peek(), revision: addonRevision.peek() }));
  const [draft, setDraft] = useState<Addon>(blank);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const agentNames = [...new Set([...agents.value.map((a) => a.name), ...draft.agents])];
  const change = (patch: Partial<Addon>) => { setDraft({ ...draft, ...patch }); setError(""); };
  const save = async (remove = false) => {
    if (busy) return;
    if (!remove && (!draft.name.trim() || [...draft.name].length > 40)) return setError("Name must be 1–40 characters.");
    if (!remove && !draft.url) return setError("Enter a local address, including http:// or https:// and a port.");
    setBusy(true);
    try {
      await rpc.call(remove ? "addon.remove" : "addon.save", remove ? { id: draft.id, revision: loaded.revision } :
        { addon: { ...draft, id: draft.id || crypto.randomUUID(), name: draft.name.trim() }, revision: loaded.revision });
      A.reloadWindow();
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); setBusy(false); }
  };
  return <Modal class="dialog dialog-scroll dlg-calm" label="Add-on tabs">
    <form noValidate onSubmit={(e) => { e.preventDefault(); save(); }}>
      <div class="dlg-head"><h2>Add-on tabs</h2><span class="muted">Pin a local app such as a test dashboard.</span></div>
      <div class="dlg-body">
        <label class="field"><span>Add-on</span><select value={draft.id} disabled={busy} onChange={(e) => {
          setDraft(loaded.addons.find((a) => a.id === e.currentTarget.value) ?? blank()); setError("");
        }}><option value="">New add-on</option>{loaded.addons.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
        <label class="field"><span>Name</span><input autoFocus name="addon-name" value={draft.name} disabled={busy}
          aria-describedby={error ? "addon-error" : undefined} onInput={(e) => change({ name: e.currentTarget.value })} /></label>
        <label class="field"><span>Address</span><input name="addon-url" value={draft.url} disabled={busy} placeholder="http://localhost:5173/"
          aria-describedby={error ? "addon-error" : undefined} onInput={(e) => change({ url: e.currentTarget.value })} /></label>
        <label class="field"><span>Icon</span><select name="addon-icon" value={draft.icon} disabled={busy}
          onChange={(e) => change({ icon: e.currentTarget.value })}>{iconNames().map((n) => <option key={n} value={n}>{n}</option>)}</select></label>
        <fieldset disabled={busy}><legend>Agents it may message</legend>{agentNames.map((name) => <label class="check-row" key={name}>
          <input type="checkbox" checked={draft.agents.includes(name)} onChange={(e) => change({ agents: e.currentTarget.checked
            ? [...draft.agents, name] : draft.agents.filter((n) => n !== name) })} /> {name}{!agents.value.some((a) => a.name === name) && " (removed)"}
        </label>)}{!agentNames.length && <span class="muted">Create a named agent to enable messages.</span>}</fieldset>
        <p class="muted">Saving reloads this window. Terminal sessions keep running.</p>
        {error && <p class="form-error" id="addon-error" role="alert">{error}</p>}
      </div>
      <div class="dlg-foot">
        {draft.id && <button type="button" class="btn btn-danger" disabled={busy} onClick={() => save(true)}>Remove</button>}
        <button type="button" class="btn" disabled={busy} onClick={close}>Cancel</button>
        <button type="submit" class="btn btn-primary" disabled={busy}>Save</button>
      </div>
    </form>
  </Modal>;
}

function CacheSettingsDialog() {
  // What the dialog opened with: only fields edited here are sent, so a change another window
  // saved meanwhile to a field left alone is never reverted.
  const [opened] = useState(() => ({
    warn: windowPrefs.value?.cache_warn ?? true,
    ttl: { ...(windowPrefs.value?.cache_ttl ?? DEFAULT_CACHE_TTL) },
  }));
  const ttl = opened.ttl;
  const [on, setOn] = useState(opened.warn);
  const [texts, setTexts] = useState<Record<keyof CacheTtl, string>>(
    // A backend from before a field was renamed doesn't send it: show its default.
    Object.fromEntries(CACHE_TTL_ROWS.map((r) => [r.key, String(ttl[r.key] ?? DEFAULT_CACHE_TTL[r.key])])) as Record<keyof CacheTtl, string>,
  );
  const [busy, setBusy] = useState(false);
  const first = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => first.current?.focus(), []);
  const parsed = CACHE_TTL_ROWS.map((r) => [r.key, parseTtl(texts[r.key])] as const);
  const ok = !busy && parsed.every(([, v]) => v !== null);
  const save = async () => {
    if (!ok) return;
    const change: { cache_warn?: boolean; cache_ttl?: Partial<CacheTtl> } = {};
    if (on !== opened.warn) change.cache_warn = on;
    const t: Partial<CacheTtl> = {};
    // Compared with what the field showed when opened, so a field an older backend didn't send
    // (shown as its default) is only sent when edited here.
    for (const [k, v] of parsed) if (v !== (ttl[k] ?? DEFAULT_CACHE_TTL[k])) t[k] = v!;
    if (Object.keys(t).length) change.cache_ttl = t;
    if (!Object.keys(change).length) return close();
    setBusy(true);
    if (await A.setCachePrefs(change)) {
      if (overlay.value?.kind === "cache_settings") close();
    } else setBusy(false);
  };
  return (
    <Modal class="dialog dialog-scroll dlg-calm cache-dlg" label="Cache warning">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
      >
        <div class="dlg-head">
          <h2>Cache warning</h2>
          <span class="muted">
            After an agent has been idle longer than its provider keeps the conversation cached, its next message
            re-reads the whole conversation at full cost. A thin bar under its terminal says so.
          </span>
        </div>
        <div class="dlg-body">
          <label class="toggle">
            <input
              ref={first}
              type="checkbox"
              class="cache-warn-on"
              checked={on}
              onChange={(e) => setOn((e.target as HTMLInputElement).checked)}
            />
            <span class="toggle-track">
              <span class="toggle-thumb" />
            </span>
            <span>Warn when an agent's cache has likely expired</span>
          </label>
          <div class={cx("cache-ttls", !on && "off")} role="group" aria-label="Cache lifetime, in minutes (0 never goes cold)">
            {CACHE_TTL_ROWS.map((r) => {
              const bad = parseTtl(texts[r.key]) === null;
              return (
                <label class="field cache-ttl-row" key={r.key}>
                  <span class="field-label">{r.label}</span>
                  <span class="cache-ttl-input">
                    <input
                      class={`cache-ttl-${r.key}`}
                      value={texts[r.key]}
                      inputMode="numeric"
                      aria-invalid={bad}
                      aria-describedby={`cache-hint-${r.key}`}
                      onInput={(e) => setTexts({ ...texts, [r.key]: (e.target as HTMLInputElement).value })}
                    />
                    <span class="muted">min</span>
                  </span>
                  <span id={`cache-hint-${r.key}`} class={cx("field-hint", bad && "field-bad")}>
                    {bad ? `A whole number of minutes, 0 (never cold) to ${CACHE_TTL_MAX}.` : `Default ${ttlText(DEFAULT_CACHE_TTL[r.key])}: ${r.hint}.`}
                  </span>
                </label>
              );
            })}
          </div>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={!ok}>Save</button>
        </div>
      </form>
    </Modal>
  );
}

/** Idle agent resets (src/auto_reset.rs): one switch, saved by this click in the window. */
function AutoResetDialog() {
  const [opened] = useState(() => windowPrefs.value?.auto_reset ?? false);
  const [on, setOn] = useState(opened);
  const [busy, setBusy] = useState(false);
  const first = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => first.current?.focus(), []);
  const save = async () => {
    if (busy) return;
    if (on === opened) return close();
    setBusy(true);
    if (await A.setAutoReset(on)) {
      if (overlay.value?.kind === "auto_reset") close();
    } else setBusy(false);
  };
  return (
    <Modal class="dialog dialog-scroll dlg-calm auto-reset-dlg" label="Idle agent resets">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
      >
        <div class="dlg-head">
          <h2>Idle agent resets</h2>
          <span class="muted" id="auto-reset-why">
            An agent with a very long conversation re-reads all of it with its next message, which uses a lot of your
            plan. Muster can give it a new conversation while it rests; it keeps its memory/ notes and reads them first.
          </span>
        </div>
        <div class="dlg-body">
          <label class="toggle">
            <input
              ref={first}
              type="checkbox"
              class="auto-reset-on"
              checked={on}
              disabled={busy}
              aria-describedby="auto-reset-why auto-reset-when"
              onChange={(e) => setOn((e.target as HTMLInputElement).checked)}
            />
            <span class="toggle-track">
              <span class="toggle-thumb" />
            </span>
            <span>Start idle agents with long conversations in a new one</span>
          </label>
          <ul id="auto-reset-when" class="auto-reset-when muted">
            <li>Named Claude agents at rest and Antigravity agents asleep: 100k tokens once their cache has expired, or
              200k after 15 minutes idle.</li>
            <li>Awake, an Antigravity agent may be running a task Muster can't see. Turn on Sleep when idle in Edit
              agent to include it.</li>
            <li>Left alone while they work, have messages waiting, or you are typing, and for a day after you prompt them.</li>
            <li>A running agent is put to sleep, and its next start is the new conversation. A notice says why each time.
              Claude agents also get a message in the Agents panel.</li>
          </ul>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={busy}>Save</button>
        </div>
      </form>
    </Modal>
  );
}

// ---------------- shortcuts ----------------

const EXTRA: { title: string; keys: string[]; group: string }[] = [
  { title: "Go to tab N", keys: ["Alt+1", "Alt+9"], group: "Navigate" },
  { title: "Focus group in direction (not in text fields)", keys: ["Alt+←↑→↓"], group: "Groups" },
  { title: "Resize focused group", keys: ["Alt+Shift+←↑→↓"], group: "Groups" },
  { title: "Copy / paste in terminal", keys: ["Ctrl+Shift+C", "Ctrl+Shift+V"], group: "View" },
  { title: "Close a tab", keys: ["Middle-click"], group: "Tab" },
  { title: "Rename (the names the tab shows)", keys: ["Double-click", "F2"], group: "Tab" },
  { title: "Reorder, move to a group, split or window", keys: ["Drag tab"], group: "Tab" },
  { title: "Group menu", keys: ["Right-click"], group: "Groups" },
  { title: "Equalize splits", keys: ["Double-click gutter"], group: "Groups" },
  { title: "Undo in a note", keys: [isMac ? "Cmd+Z" : "Ctrl+Z"], group: "Notes" },
  { title: "Redo in a note", keys: isMac ? ["Cmd+Shift+Z", "Cmd+Y"] : ["Ctrl+Shift+Z", "Ctrl+Y"], group: "Notes" },
];

type ScGroup = [string, { title: string; keys: string[] }[]];

/** Split groups into two columns of about the same height (rows + a header each). */
function balance(groups: ScGroup[]): [ScGroup[], ScGroup[]] {
  const weight = (g: ScGroup) => g[1].length + 1.5;
  const cols: [ScGroup[], ScGroup[]] = [[], []];
  const h = [0, 0];
  // Biggest groups first into the shorter column, then restore sheet order in each column.
  for (const g of [...groups].sort((a, b) => weight(b) - weight(a))) {
    const i = h[0] <= h[1] ? 0 : 1;
    cols[i].push(g);
    h[i] += weight(g);
  }
  const order = (c: ScGroup[]) => c.sort((a, b) => groups.indexOf(a) - groups.indexOf(b));
  return [order(cols[0]), order(cols[1])];
}

function Shortcuts() {
  const groups = new Map<string, { title: string; keys: string[] }[]>();
  for (const c of commands) {
    if (c.hidden || !c.keys?.length) continue;
    const g = groups.get(c.group) ?? [];
    g.push({ title: c.title, keys: c.keys });
    groups.set(c.group, g);
  }
  for (const e of EXTRA) {
    const g = groups.get(e.group) ?? [];
    g.push(e);
    groups.set(e.group, g);
  }
  const altTerm = prefs.value.altToTerminal;
  const cols = balance([...groups]);
  return (
    <Modal class="shortcuts" label="Keyboard shortcuts">
      <div class="dlg-head">
        <h2>Keyboard shortcuts</h2>
        <span class="muted">
          {altTerm
            ? "Terminal gets Alt keys is on: in a terminal only Alt+Shift+… and Ctrl+Shift+… shortcuts apply."
            : "App shortcuts work even while a terminal has focus. Text fields keep Alt+letters and Alt+arrows."}
        </span>
      </div>
      <div class="sc-grid">
        {cols.map((col, ci) => (
          <div class="sc-col" key={ci}>
            {col.map(([g, list]) => (
              <section class="sc-group" key={g}>
                <h3>{g}</h3>
                {list.map((it) => (
                  <div class="sc-row" key={it.title}>
                    <span>{it.title}</span>
                    <span class="sc-keys">
                      {it.keys.map((k, i) => (
                        <>
                          {i > 0 && <span class="sc-or">{it.title === "Go to tab N" ? "…" : "or"}</span>}
                          <Kbd k={k} />
                        </>
                      ))}
                    </span>
                  </div>
                ))}
              </section>
            ))}
          </div>
        ))}
      </div>
      <div class="sc-foot">
        <span>
          Shells and agents use Alt for word motion. Command palette → <b>Terminal gets Alt keys</b>{" "}
          hands them over ({altTerm ? "on" : "off"}). Ctrl+Shift+T/N may be taken by the browser: Alt+T and
          Alt+Shift+N always work.
        </span>
      </div>
    </Modal>
  );
}

// ---------------- confirm ----------------

function Confirm(
  props: {
    title: string;
    body: string | string[];
    confirmLabel: string;
    danger?: boolean;
    run: () => void;
    secondary?: { label: string; run: () => void };
  },
) {
  const ok = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  // A stray Enter must not destroy anything: destructive confirms start on Cancel.
  useLayoutEffect(() => (props.danger ? cancel : ok).current?.focus(), []);
  return (
    <Modal class="dialog dlg-calm confirm-dlg" label={props.title} describedBy="confirm-body">
      <div class="dlg-head">
        <h2>{props.title}</h2>
      </div>
      <div class="dlg-body" id="confirm-body">
        {(Array.isArray(props.body) ? props.body : [props.body]).map((text, i) => <p key={i}>{text}</p>)}
      </div>
      <div class="dlg-foot">
        <button ref={cancel} type="button" class="btn" onClick={close}>Cancel</button>
        {props.secondary && (
          <button
            type="button"
            class="btn"
            onClick={() => {
              // Back to the terminal, as Cancel does (the dialog's own focus memory pointed
              // at a button that is gone).
              close();
              props.secondary!.run();
            }}
          >
            {props.secondary.label}
          </button>
        )}
        <button
          ref={ok}
          type="button"
          class={cx("btn", props.danger ? "btn-danger" : "btn-primary")}
          onClick={() => {
            close();
            props.run();
          }}
        >
          {props.confirmLabel}
        </button>
      </div>
    </Modal>
  );
}

// ---------------- shut down, restart ----------------

/** "Shut down Muster…" (what `muster stop` does) and "Restart Muster…" (that, then `muster`
 * again by itself), from the window. Both end every session; Cancel is the default. Once
 * confirmed there is no way back (the request can't be withdrawn, and a restart's checks may
 * take a while before every session ends), so the dialog then only says it is under way, with
 * no Cancel; Escape, the backdrop and shortcuts no longer close or replace it
 * (`lifecycleChecking`, shared with the keys). */
function Lifecycle({ restart }: { restart: boolean }) {
  const cancel = useRef<HTMLButtonElement>(null);
  const busy = lifecycleChecking.value !== null;
  useLayoutEffect(() => cancel.current?.focus(), []);
  const running = [...sessions.value.values()].filter((s) => s.state !== "exited");
  const label = restart ? "Restart Muster" : "Shut down Muster";
  const go = () => {
    (restart ? A.restartMuster() : A.shutDown()).finally(() => (overlay.value = null));
  };
  return (
    <Modal
      class="dialog dlg-calm confirm-dlg"
      label={label}
      describedBy="lifecycle-body"
      onClose={() => {
        if (!lifecycleChecking.peek()) close();
      }}
    >
      <div class="dlg-head">
        <h2>{busy ? label : `${label}?`}</h2>
      </div>
      {busy
        ? (
          <div class="dlg-body" id="lifecycle-body">
            <p role="status">
              <Spinner size={12} />{" "}
              {restart ? "Checking that Muster can restart…" : "Shutting down Muster…"}
            </p>
            <p class="muted">
              {restart
                ? "Nothing has stopped yet. If the check passes, every session ends and Muster starts again; if not, this window says why."
                : "Every session is ending."}
            </p>
          </div>
        )
        : (
          <>
            <div class="dlg-body" id="lifecycle-body">
              <p>
                {restart
                  ? "This stops the Muster backend and its terminal host, in every window, then starts them again. Every terminal closes and every agent in them stops."
                  : "This stops the Muster backend and its terminal host, in every window. Every terminal closes and every agent in them stops."}
              </p>
              <p>{running.length ? <strong>{runningText(running)}</strong> : runningText(running)}</p>
              <p class="muted">
                {restart
                  ? "Windows reconnect by themselves. Claude tabs can be restarted afterwards and reopen their conversation."
                  : <>Run <code>muster</code> to start it again.</>}
              </p>
            </div>
            <div class="dlg-foot">
              <button ref={cancel} type="button" class="btn" onClick={close}>Cancel</button>
              <button type="button" class="btn btn-danger" onClick={go}>
                {restart ? "Restart" : "Shut down"}
              </button>
            </div>
          </>
        )}
    </Modal>
  );
}

// ---------------- toasts ----------------

export function Toasts() {
  const list = toasts.value;
  return (
    <div class="toasts">
      <UpdateBanner />
      <div class="toast-list" role="status" aria-live="polite">
        {list.map((t) => (
          <div key={t.id} class={cx("toast", "toast-" + t.level)}>
            {t.level === "success" ? <IconCheck size={14} /> : <span class="toast-dot" />}
            <span class="toast-text">{t.text}</span>
            {t.action && (
              <button
                type="button"
                class="toast-action"
                onClick={() => {
                  dismissToast(t.id);
                  t.action!.run();
                }}
              >
                {t.action.label}
              </button>
            )}
            <button type="button" class="toast-x" aria-label="Dismiss" onClick={() => dismissToast(t.id)}>
              <IconX size={12} />
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
