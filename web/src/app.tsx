// Entry point: wires rpc -> state -> terminals, renders the shell.
import "@xterm/xterm/css/xterm.css";
import "./styles.css";
import "./cards.css";
import { ActionRail } from "./components/ActionRail.tsx";
import { render } from "preact";
import { computed, effect } from "@preact/signals";
import { useEffect, useRef, useState } from "preact/hooks";
import { connStatus, rpc } from "./rpc.ts";
import {
  agentMessages,
  activeChannel,
  drawerFocused,
  activeChannelId,
  channelLayout,
  agents,
  agentFilter,
  openRouter,
  schedules,
  scheduleRuns,
  scheduleSettings,
  fullscreen,
  applyEvent,
  applyHello,
  connectionClosed,
  daemonRestarting,
  daemonStopped,
  displaced,
  focusedSession,
  focusedTabId,
  helloDone,
  helloEpoch,
  hereIds,
  layout,
  meta,
  prefs,
  removedSessionListeners,
  sessions,
  panels,
  stoppedReason,
  toast,
  updateLayout,
  windowId,
  windowLostListeners,
  windowTakenListeners,
  windowPrefs,
  windowChannels,
  windowSessions,
  visibleIds,
  windowsSupported,
  workspaces,
} from "./state.ts";
import { canCloseWindow, isNative, setNativeDecorations } from "./native.ts";
import * as terms from "./terms.ts";
import * as A from "./actions.ts";
import { installKeys } from "./keys.ts";
import { notes } from "./notes.ts";
import { WindowControls } from "./components/WindowControls.tsx";
import { TerminalDrawer } from "./components/TerminalDrawer.tsx";
import { StatusLine } from "./components/StatusLine.tsx";
import { Overlays, Toasts } from "./components/Overlays.tsx";
import { closeMenu, MenuHost } from "./components/Menu.tsx";
import { Displaced } from "./components/Displaced.tsx";
import { Sidebar } from "./components/Sidebar.tsx";
import { agentCard } from "./components/AgentCard.tsx";
import { Kbd, TooltipHost } from "./components/common.tsx";
import { FolderInput } from "./components/FolderInput.tsx";
import { SplitView } from "./layout/SplitView.tsx";
import { PanelLayer } from "./panels/PanelView.tsx";
import { DragOverlay } from "./layout/dnd.tsx";
import { LaunchButtons } from "./layout/Pane.tsx";
import { focusPane, paneOfSession, panelId } from "./layout/tree.ts";
import { endPanelPeek } from "./card_peek.ts";
import { windowParam } from "./model.ts";
import { RESTART_WAIT_MS } from "./updates.ts";
import "./prs_notice.ts";
import type { SessionKind } from "./types.ts";
import { tildify } from "./util.ts";

// ---------- theme ----------
const mq = matchMedia("(prefers-color-scheme: light)");
function applyThemePref() {
  const t = prefs.value.theme;
  const eff = t === "system" ? (mq.matches ? "light" : "dark") : t;
  document.documentElement.dataset.theme = eff;
  // Terminal colours come from CSS vars; recompute after the attribute lands.
  terms.applyTheme();
}
effect(applyThemePref);
mq.addEventListener("change", applyThemePref);

// ---------- which window this client shows ----------
// A launcher may ask for a window with `#window=<id>` (`muster open --window N`). It wins over
// the one this tab had; keep it in sessionStorage (a reload reclaims it) and drop it from the URL.
{
  const w = windowParam(location.hash);
  if (w !== null) {
    A.rememberWindow(w);
    const params = new URLSearchParams(location.hash.slice(1));
    params.delete("window");
    const rest = params.toString();
    history.replaceState(null, "", location.pathname + location.search + (rest ? "#" + rest : ""));
  }
}

// ---------- wiring ----------
// Also when another window changes it.
const fontSize = computed(() => prefs.value.fontSize);
effect(() => terms.setFontSize(fontSize.value));
terms.setInputPaused((sid) => !!sessions.value.get(sid)?.input_interrupted);
terms.onTerminalError((text) => toast("error", text));
// A click on a Muster link in a terminal shows what it names: a closed note opens as a tab of the
// terminal's own group (in its channel), not in a new split.
terms.onMusterLink((link, sid) => void A.showLink(link, sid));

rpc.onHello = async (h, reconnect) => {
  applyHello(h);
  A.deliveriesNeedReview(h.paused_deliveries ?? []);
  if (reconnect) {
    A.backendRestarted();
    A.restartHello(h);
  }
  // Re-claim on every hello: after a reconnect the daemon released our window.
  await A.claimWindow();
  if (reconnect) terms.reattachAll();
};
rpc.onEvent = applyEvent;
rpc.onClosed = connectionClosed;

// Muster is shutting down (this window's "Shut down Muster", or another's): don't reconnect;
// the stopped screen says how to start it again.
effect(() => {
  if (daemonStopped.value) rpc.suspend();
});

// Muster is restarting: the window keeps reconnecting; a new backend that never answers ends in
// the stopped screen's guidance.
effect(() => {
  if (!daemonRestarting.value) return;
  const t = setTimeout(() => A.restartTimedOut(), RESTART_WAIT_MS);
  return () => clearTimeout(t);
});

// The system title bar follows the shared preference in every native window (new windows are
// built with it already).
effect(() => {
  const p = windowPrefs.value;
  if (p && isNative) setNativeDecorations(p.decorations);
});

windowLostListeners.push(() => A.claimWindow());
windowTakenListeners.push((id) => {
  closeMenu();
  A.windowTaken(id);
});
addEventListener("focus", () => A.windowFocused());

removedSessionListeners.push((id) => terms.dispose(id));
// Restarts need no client action: the daemon follows the session and sends a fresh replay.

// Only this window's tabs stream here: detach terminals whose tab moved to another window (they
// stay cached for a while in case it comes back).
effect(() => {
  const here = hereIds.value;
  const all = sessions.value;
  if (!helloDone.value || (windowsSupported.value && windowId.value === null)) return;
  for (const sid of terms.attachedSids()) {
    if (all.has(sid) && !here.has(sid)) terms.detach(sid);
  }
});

terms.onTerminalFocus((sid) => {
  const l = layout.value;
  const p = l ? paneOfSession(l.root, sid) : null;
  if (l && p && l.focus !== p.id) updateLayout((x) => focusPane(x, p.id));
});

// The focused tab closed or moved to another window while its terminal had focus: focus falls to
// <body>, so hand it to the tab that took its place (never steal it from a dialog or field).
effect(() => {
  // Cycling tabs or focusing a neighbouring group can select a panel without going through Jump.
  const tab = focusedTabId.value;
  const id = tab === null ? null : panelId(tab);
  if (id !== null) endPanelPeek(id);
  const a = document.activeElement;
  if (!a || a === document.body) A.focusActiveTerminalSoon();
});

addEventListener("focusin", (e) => {
  drawerFocused.value = !!(e.target as Element)?.closest?.(".terminal-drawer");
});

installKeys();
rpc.start();

// Read-only debug handle (used by dev/e2e.ts; handy in devtools).
(globalThis as Record<string, unknown>).__muster = {
  rpc,
  layout,
  sessions,
  panels,
  notes,
  windowChannels,
  windowSessions,
  windowId,
  displaced,
  focusedSession,
  agents,
  openRouter,
  agentMessages,
  activeChannelId,
  channelLayout,
  agentCard,
  agentFilter,
  schedules,
  scheduleRuns,
  scheduleSettings,
  helloEpoch,
  fullscreen,
  prefs,
  termText: (sid: number) => {
    const t = terms.terminal(sid);
    if (!t) return null;
    const b = t.buffer.active;
    const out: string[] = [];
    for (let i = 0; i < b.length; i++) out.push(b.getLine(i)?.translateToString(true) ?? "");
    return out.join("\n");
  },
  attached: () => terms.attachedSids(),
  /** The live (mutable) xterm instance of a session, for fixtures and latency probes. */
  term: (sid: number) => terms.terminal(sid),
};

// ---------- components ----------

const KINDS: SessionKind[] = ["claude", "codex", "shell", "antigravity"];

function EmptyLauncher({ pick, children }: { pick?: (kind: SessionKind) => void; children: preact.ComponentChildren }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (document.activeElement === document.body || !document.activeElement) ref.current?.focus();
  }, []);
  return <div class="welcome empty" ref={ref} tabIndex={-1} onKeyDown={(e) => {
    if (!pick || e.repeat || e.altKey || e.ctrlKey || e.metaKey ||
      (e.target as HTMLElement).closest("input, textarea, select, [contenteditable=true]")) return;
    const kind = KINDS.find((_, i) => String(i + 1) === e.key);
    if (kind) {
      e.preventDefault();
      pick(kind);
    }
  }}>{children}</div>;
}

function useLauncherPick(start: (kind: SessionKind) => Promise<unknown>) {
  const pending = useRef(false);
  return async (kind: SessionKind) => {
    if (pending.current) return;
    pending.current = true;
    try {
      await start(kind);
    } finally {
      pending.current = false;
    }
  };
}

/** A window with no tabs: pick a folder and what to run (keys 1–4). The first tab starts a
 * group. */
function EmptyWindow() {
  const home = meta.value.home;
  const [folder, setFolder] = useState(() => tildify(A.defaultFolder(), home));
  const first = !workspaces.value.length;
  const pick = useLauncherPick(async (k) => {
    if (!folder.trim()) return;
    try {
      await A.createTab({ path: folder.trim(), agent: k, worktree: false });
    } catch (e) {
      toast("error", `Couldn't open a tab: ${e instanceof Error ? e.message : e}`);
    }
  });
  return (
    <EmptyLauncher pick={pick}>
      <div class="empty-controls">
        <WindowControls empty />
      </div>
      <div class="welcome-card empty-window">
        <div class="welcome-mark">m</div>
        <h1>{first ? "Welcome to muster" : "No channels in this window"}</h1>
        <p>
          {first
            ? "Keep each project's agents, terminals and notes in its own tiled workspace."
            : "Pick a project folder and what to start in its first channel."}
        </p>
        <label class="field empty-folder">
          <span class="field-label">Folder</span>
          <FolderInput value={folder} onChange={setFolder} />
        </label>
        <LaunchButtons pick={pick} last={prefs.value.lastAgent} />
        <div class="welcome-keys">
          <span>
            <Kbd k="Ctrl+Space" /> jump
          </span>
          <span>
            <Kbd k="Alt+Shift+N" /> more options
          </span>
          <span>
            <Kbd k="Alt+/" /> shortcuts
          </span>
        </div>
      </div>
    </EmptyLauncher>
  );
}

function EmptyChannel() {
  const c = activeChannel.value;
  const pick = useLauncherPick(async (kind) => { if (c) await A.spawn(c.id, kind); });
  return <EmptyLauncher pick={c ? pick : undefined}>
    <div class="empty-controls"><WindowControls empty /></div>
    <div class="welcome-card empty-channel">
      <h1>{c?.name ?? "Notes"}</h1>
      <p>{c ? "Open a terminal or note to start working in this channel." : "Open a note or create a channel for your project."}</p>
      {c && <>
        <div class="empty-channel-path">{tildify(c.cwd, meta.value.home)}</div>
        <LaunchButtons pick={pick} last={prefs.value.lastAgent} />
      </>}
      <div class="empty-channel-actions">
        <button type="button" class="btn" onClick={() => A.newNote()}>New note</button>
        <button type="button" class="btn" onClick={() => A.newTabDialog()}>New channel…</button>
      </div>
    </div>
  </EmptyLauncher>;
}

/** After `daemon_stopping`: replaces whatever had focus (maybe a terminal), so it takes the
 * focus and is announced as an alert dialog. */
function Stopped() {
  const ref = useRef<HTMLDivElement>(null);
  const [notYet, setNotYet] = useState(false);
  useEffect(() => ref.current?.focus(), []);
  // Reloading while nothing answers would replace this page with the browser's own
  // "can't reach 127.0.0.1" error, which has no way back. Check first.
  // Cleared first, so a repeated failure is announced again.
  const reconnect = () => {
    setNotYet(false);
    fetch(location.href, { cache: "no-store" }).then(() => location.reload(), () => setNotYet(true));
  };
  return (
    <div class="splash">
      <div
        ref={ref}
        class="welcome-card"
        role="alertdialog"
        aria-labelledby="stopped-title"
        aria-describedby="stopped-text"
        tabIndex={-1}
      >
        {stoppedReason.value === "restart_failed"
          ? (
            <>
              <h1 id="stopped-title">Muster didn't come back</h1>
              <p id="stopped-text">
                The restart didn't finish: no new Muster has answered for 3 minutes. Sessions may have ended, or some
                may still be running. In a terminal, run <code>muster stop</code>, then <code>muster</code> (it says
                what went wrong, when it knows). Then reconnect.
              </p>
              <p class="muted">
                If <code>muster stop</code> says the backend didn't stop, or that a restart is under way, wait a
                minute and run it again.
              </p>
            </>
          )
          : (
            <>
              <h1 id="stopped-title">Muster is shut down</h1>
              <p id="stopped-text">
                Every session has ended. Run <code>muster</code> to start it again, then reconnect.
              </p>
            </>
          )}
        <p class="muted" role="status">
          {notYet && "Muster isn't running yet. Start it with muster in a terminal, then try again."}
        </p>
        <div class="splash-actions">
          {canCloseWindow() && <button type="button" class="btn" onClick={() => A.closeWindow()}>Close window</button>}
          <button type="button" class="btn btn-primary" onClick={reconnect}>Reconnect</button>
        </div>
      </div>
    </div>
  );
}

/** After `daemon_stopping {reason: "restart"}`, until the new backend answers: like the stopped
 * screen it takes the focus (a terminal may have had it), but nothing needs doing. */
function Restarting() {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => ref.current?.focus(), []);
  return (
    <div class="splash">
      <div
        ref={ref}
        class="welcome-card"
        role="alertdialog"
        aria-labelledby="restarting-title"
        aria-describedby="restarting-text"
        tabIndex={-1}
      >
        <div class="welcome-mark pulse">m</div>
        <h1 id="restarting-title">Restarting Muster…</h1>
        <p id="restarting-text">
          Every session is ending. Muster starts again by itself and this window reconnects. Claude tabs can then
          be restarted to reopen their conversations.
        </p>
      </div>
    </div>
  );
}

function Splash() {
  const s = connStatus.value;
  if (daemonStopped.value) return <Stopped />;
  if (s === "incompatible") {
    // After a restart the sessions have ended and the new Muster brings its own interface.
    if (daemonRestarting.value) {
      return (
        <div class="splash">
          <div class="welcome-card" role="alertdialog" aria-labelledby="restarted-ui-title" aria-describedby="restarted-ui-text">
            <h1 id="restarted-ui-title">Muster restarted with a new interface</h1>
            <p id="restarted-ui-text">
              Every session ended with the restart. Reload this window to use the new interface; Claude tabs can then
              be restarted to reopen their conversations.
            </p>
            <div class="splash-actions">
              <button type="button" class="btn btn-primary" onClick={() => location.reload()}>Reload window</button>
            </div>
          </div>
        </div>
      );
    }
    return <div class="splash"><div class="welcome-card"><h1>UI update required</h1>
      <p>Install a UI compatible with this backend, then refresh. Your terminals remain running.</p>
    </div></div>;
  }
  if (daemonRestarting.value) return <Restarting />;
  if (s === "no_token") {
    return (
      <div class="splash">
        <div class="welcome-card">
          <h1>Not signed in</h1>
          <p>
            This launch link has expired or was already used. Run <code>muster</code>{" "}
            again, or open the link printed by <code>muster url</code>. Access is kept for this tab only.
          </p>
        </div>
      </div>
    );
  }
  if (displaced.value) return <Displaced />;
  return (
    <div class="splash">
      <div class="splash-inner">
        <div class="welcome-mark pulse">m</div>
        <div class="muted">
          {s === "reconnecting" ? "Can't reach the muster daemon. Retrying…" : "Connecting…"}
        </div>
      </div>
    </div>
  );
}

function App() {
  const ready = helloDone.value && (!windowsSupported.value || windowId.value !== null);
  if (!ready || connStatus.value === "incompatible" || daemonStopped.value || daemonRestarting.value) {
    return (
      <>
        <Splash />
        <Toasts />
      </>
    );
  }
  const l = layout.value;
  return (
    <div class={fullscreen.value === null ? "app" : "app fullscreen"}>
      <div class="app-body">
        <Sidebar />
        <ActionRail />
        <main class="content">
          <div class="panes">
            {l && visibleIds.value.size ? <SplitView key={activeChannelId.value ?? "empty"} layout={l} />
              : activeChannelId.value !== null ? <EmptyChannel /> : <EmptyWindow />}
            <PanelLayer />
          </div>
          <TerminalDrawer key={activeChannelId.value ?? "empty"} />
        </main>
      </div>
      {prefs.value.statusLine && <StatusLine />}
      <Overlays />
      <MenuHost />
      <DragOverlay />
      <TooltipHost />
      <Toasts />
    </div>
  );
}

render(<App />, document.getElementById("app")!);
