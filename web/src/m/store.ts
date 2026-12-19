import { batch, computed, signal } from "@preact/signals";
import { connStatus, rpc } from "../rpc.ts";
import { approvalParams, type Channel, type Decision, type SessionInfo } from "../types.ts";
import { load, save } from "../util.ts";
import {
  type AttachInfo,
  type Grid,
  normalizeCode,
  noteSession,
  type ProgramScroll,
  sessionAsleep,
  type Since,
} from "./logic.ts";

export interface Device {
  id: number;
  name: string;
  scopes: string[];
  created_at: number;
  last_seen_at: number;
  expires_at: number;
}
interface Prefs {
  fontSize: number;
  termSize: "follow" | "keep";
}
interface Viewer {
  sid: number;
  receive(type: number, payload: Uint8Array): void;
  attachInfo(info: AttachInfo): void;
  since(): Since | null;
  disconnected(): void;
  update(info: SessionInfo): void;
  grid(): Grid | null;
}
/** Replay sizes (docs/ANDROID.md "Reconnect and battery"). Opening a session brings up to 256 KiB
 * of its history; coming back to it (the app was in the background, or the connection dropped)
 * brings only the output it missed when that is at most 64 KiB, else a 64 KiB screen with as
 * much recent history as fits. */
const OPEN_REPLAY_BYTES = 262144;
const RESUME_REPLAY_BYTES = 65536;
/** While visible, the phone checks every so often that its connection still answers; a dead one
 * (a network change can leave it looking open) is replaced at once. */
const PING_EVERY_MS = 25000;
const PING_TIMEOUT_MS = 10000;

const stored = load<Prefs>("m.prefs", { fontSize: 13, termSize: "follow" });
export const prefs = signal<Prefs>({
  fontSize: Math.max(7, Math.min(20, Number(stored?.fontSize) || 13)),
  termSize: stored?.termSize === "keep" ? "keep" : "follow",
});
export const sessions = signal(new Map<number, SessionInfo>());
export const channels = signal(new Map<number, Channel>());
export const device = signal<Device | null>(null);
export const auth = signal<"checking" | "paired" | "unpaired" | "offline">("checking");
export const selected = signal<number | null>(null);
export const online = signal(navigator.onLine);
export const pairError = signal("");
export const pairBusy = signal(false);
export const toast = signal("");
/** Counts `push_changed` events (this phone's alert status changed in the daemon). */
export const pushChanged = signal(0);
export const ready = computed(() => auth.value === "paired" && connStatus.value === "open");
export const canInteract = computed(() =>
  ready.value && !!device.value?.scopes.some((s) => s === "interact" || s === "manage")
);
/** How far the phone scrolled each session's full-screen program back (web/src/m/term.ts), kept
 * while its view is closed and updated from every session's events, viewed or not. */
export const programScroll = new Map<number, ProgramScroll>();
let viewer: Viewer | null = null;
let attached: number | null = null;
let toastTimer = 0;
let authVersion = 0;

export function setPrefs(next: Partial<Prefs>) {
  prefs.value = { ...prefs.value, ...next };
  save("m.prefs", prefs.peek());
}
export function notify(message: string) {
  toast.value = message;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toast.value = "", 4000);
}
export const errorText = (e: unknown) => e instanceof Error ? e.message : String(e);

async function deviceRequest(path: string, body?: unknown): Promise<Response> {
  return await fetch(`/api/device/${path}`, {
    method: path === "me" ? "GET" : "POST",
    credentials: "same-origin",
    headers: path === "me" ? {} : { "Content-Type": "application/json", "X-Muster": "1" },
    body: body === undefined ? undefined : JSON.stringify(body),
    cache: "no-store",
    signal: AbortSignal.timeout(10000),
  });
}

async function checkDevice(): Promise<boolean> {
  const version = ++authVersion;
  try {
    const response = await deviceRequest("me");
    if (version !== authVersion) return false;
    if (response.status === 401) {
      batch(() => {
        device.value = null;
        auth.value = "unpaired";
        sessions.value = new Map();
        channels.value = new Map();
      });
      rpc.suspend();
      return false;
    }
    if (!response.ok) throw new Error("Could not reach Muster");
    const result = await response.json();
    if (version !== authVersion) return false;
    batch(() => {
      device.value = result.device;
      auth.value = "paired";
    });
    return true;
  } catch {
    if (version === authVersion && !device.peek()) auth.value = "offline";
    return false;
  }
}

let retryTimer = 0;
let retryDelay = 1000;
function stopRetrying() {
  clearTimeout(retryTimer);
  retryTimer = 0;
}
/** Check the device, then connect. While the page is visible and Muster can't be reached (the
 * device check fails without saying "unpaired"), it tries again, waiting 1, 2, 4… up to 10 s:
 * neither `online` nor `visibilitychange` may fire again to restart it. */
export async function reconnect() {
  stopRetrying();
  if (document.visibilityState !== "visible" || pairBusy.peek()) return;
  if (await checkDevice()) {
    retryDelay = 1000;
    if (document.visibilityState === "visible") rpc.resume();
    return;
  }
  if (auth.peek() === "unpaired" || document.visibilityState !== "visible" || retryTimer) return;
  retryTimer = setTimeout(reconnect, retryDelay);
  retryDelay = Math.min(10000, retryDelay * 2);
}

export async function pair(code: string) {
  if (pairBusy.peek()) return;
  pairBusy.value = true;
  pairError.value = "";
  ++authVersion;
  // The code lives only in the URL: keep it for a reload unless the daemon took or refused it.
  let spent = false;
  let failure = "";
  try {
    const platform = (navigator as Navigator & { userAgentData?: { platform?: string } }).userAgentData
      ?.platform;
    const name = /android/i.test(platform ?? navigator.userAgent) ? "Android phone" : "Phone";
    const response = await deviceRequest("pair", { code: normalizeCode(code), name });
    if (response.status === 429) throw new Error("Too many attempts. Wait a minute, then try again.");
    spent = response.ok || response.status === 403;
    const result = await response.json();
    if (!response.ok) {
      throw new Error(result.error?.message ?? "Code expired. Run muster pair for a new code.");
    }
    batch(() => {
      device.value = result.device;
      auth.value = "paired";
    });
    // A socket still open from before belongs to the old cookie's device: start over.
    rpc.suspend();
    if (document.visibilityState === "visible") rpc.resume();
  } catch (e) {
    failure = errorText(e);
  } finally {
    if (spent) {
      const hash = new URLSearchParams(location.hash.slice(1));
      hash.delete("pair");
      history.replaceState(
        history.state,
        "",
        location.pathname + location.search + (hash.size ? `#${hash}` : ""),
      );
    }
    pairBusy.value = false;
  }
  if (!failure) return;
  // A phone that is already paired stays paired (e.g. an old QR code opened again).
  await reconnect();
  if (auth.peek() === "paired") notify(`Pairing failed: ${failure}`);
  else {
    auth.value = "unpaired";
    pairError.value = failure;
  }
}

export async function logout() {
  try {
    const response = await deviceRequest("logout");
    if (!response.ok && response.status !== 401) {
      throw new Error("Could not log out. Try again when connected.");
    }
    ++authVersion;
    device.value = null;
    auth.value = "unpaired";
    sessions.value = new Map();
    channels.value = new Map();
    selected.value = null;
    history.replaceState(null, "", location.pathname);
    rpc.suspend();
  } catch (e) {
    notify(errorText(e));
  }
}

/** Whether the current viewer was attached before (a reattach after a reconnect). */
let viewerAttached = false;
function attach() {
  if (!viewer || !ready.peek() || attached === viewer.sid) return;
  const current = viewer;
  attached = current.sid;
  const since = current.since();
  const params = since ? { id: current.sid, replay: { since }, replay_bytes: RESUME_REPLAY_BYTES } : {
    id: current.sid,
    replay: "screen",
    replay_bytes: viewerAttached ? RESUME_REPLAY_BYTES : OPEN_REPLAY_BYTES,
  };
  viewerAttached = true;
  rpc.call("session.attach", params).catch((e) => {
    if (viewer === current && rpc.isOpen) notify(errorText(e));
  });
}

let helloCount = 0;
let pinging = false;
/** A connection that doesn't answer a ping within PING_TIMEOUT_MS is dropped and replaced. */
async function heartbeat() {
  if (pinging || document.visibilityState !== "visible" || !rpc.isOpen) return;
  pinging = true;
  const connection = helloCount;
  let timer = 0;
  const timedOut = new Promise<"timeout">((resolve) =>
    timer = setTimeout(() => resolve("timeout"), PING_TIMEOUT_MS)
  );
  try {
    const answer = await Promise.race([rpc.call("ping").then(() => "ok", () => "error"), timedOut]);
    if (answer === "timeout" && connection === helloCount && rpc.isOpen) {
      rpc.suspend();
      reconnect();
    }
  } finally {
    clearTimeout(timer);
    pinging = false;
  }
}

export function bindTerminal(next: Viewer | null) {
  if (attached !== null && rpc.isOpen) rpc.call("session.detach", { id: attached }).catch(() => {});
  attached = null;
  viewer = next;
  viewerAttached = false;
  attach();
}

export function markOpened(s: SessionInfo) {
  if (canInteract.peek()) rpc.call("channel.mark_read", { id: s.channel_id }).catch(() => {});
}
export function openSession(s: SessionInfo) {
  openSessionId(s.id);
}
/** Also from a tapped alert while the app is open (the service worker's message). */
export function openSessionId(id: number) {
  if (selected.peek() === id) return;
  history.pushState({ musterSession: true }, "", `#s=${id}`);
  selected.value = id;
}
export function closeSession() {
  if (history.state?.musterSession) history.back();
  else {
    history.replaceState(null, "", location.pathname);
    selected.value = null;
  }
}

let viewOnlyScrollNoted = false;
/** Wheel reports that scroll a full-screen program (Claude Code) back through its own history,
 * sent like a desktop terminal's mouse wheel: raw input, without the resize `act` does in
 * `follow`. False when this device can't send input (view access only, or disconnected). */
export function scrollProgram(sid: number, data: Uint8Array): boolean {
  if (!canInteract.peek()) {
    if (ready.peek() && !viewOnlyScrollNoted) {
      viewOnlyScrollNoted = true;
      notify(
        "View-only device: it can't scroll back in a full-screen agent. To allow it, run muster pair " +
          "on your computer and pair this phone again.",
      );
    }
    return false;
  }
  const s = sessions.peek().get(sid);
  // An asleep agent's tab takes typing: the daemon holds it and wakes the agent (src/sleep.rs).
  if (!s || (s.state === "exited" && !sessionAsleep(s)) || !rpc.isOpen) return false;
  // Raw bytes: a legacy mouse report is one byte per value, never UTF-8.
  rpc.sendInput(sid, data);
  return true;
}

async function resize(s: SessionInfo, target: Grid) {
  const current = sessions.peek().get(s.id) ?? s;
  if (current.size_owner !== `device:${device.peek()!.id}` ||
    current.cols !== target.cols || current.rows !== target.rows) {
    await rpc.call("session.resize", { id: s.id, ...target });
  }
}

// Fit on local layout changes and reconnection. Never echo a desktop resize.
export function fitViewer(term: Viewer) {
  const s = sessions.peek().get(term.sid);
  if (!s || viewer !== term || !canInteract.peek() || document.hidden ||
    prefs.peek().termSize !== "follow" || s.state === "exited") return;
  const target = term.grid();
  // Best effort. An explicit action retries and reports any failure.
  if (target) resize(s, target).catch(() => {});
}

/** Recheck ownership before input. Approval uses the version rendered by its caller. */
export async function act<T = unknown>(s: SessionInfo, method: string, params: object = {}, grid?: Grid) {
  if (!canInteract.peek()) {
    throw new Error(ready.peek() ? "This device has view access only" : "Disconnected");
  }
  // A message to an asleep agent wakes it (src/sleep.rs); nothing else reaches a stopped run.
  if (s.state === "exited" && !(sessionAsleep(s) && method === "session.send")) {
    throw new Error(sessionAsleep(s) ? `${s.name} is asleep: send it a message to wake it` : "Session exited");
  }
  if (prefs.peek().termSize === "follow" && method !== "session.interrupt") {
    const target = viewer?.sid === s.id ? viewer.grid() : grid;
    if (target === undefined) throw new Error("Open the session to measure the terminal");
    // A null grid means rotation with the keyboard open. Input can still
    // use the existing PTY until we have a reliable height.
    if (target) await resize(s, target);
  }
  return await rpc.call<T>(method, { id: s.id, ...params });
}
export function approve(s: SessionInfo, decision: Decision, grid?: Grid) {
  return act(s, "session.approve", approvalParams(s, decision), grid);
}

export function start() {
  const readLocation = () => {
    const sid = Number(new URLSearchParams(location.hash.slice(1)).get("s"));
    selected.value = Number.isSafeInteger(sid) && sid > 0 ? sid : null;
  };
  readLocation();
  if (selected.peek() && !history.state?.musterSession) {
    const hash = location.hash;
    history.replaceState(null, "", location.pathname);
    history.pushState({ musterSession: true }, "", hash);
  }
  addEventListener("popstate", readLocation);
  addEventListener("hashchange", () => {
    // A pairing link opened while the app is already loaded only changes the hash.
    const code = new URLSearchParams(location.hash.slice(1)).get("pair");
    if (code) pair(code);
    else readLocation();
  });
  rpc.onHello = (hello) => {
    helloCount++;
    viewer?.disconnected();
    batch(() => {
      sessions.value = new Map(hello.sessions.map((s) => [s.id, s]));
      channels.value = new Map(hello.channels.map((c) => [c.id, c]));
    });
    for (const id of programScroll.keys()) if (!sessions.peek().has(id)) programScroll.delete(id);
    for (const s of hello.sessions) noteSession(programScroll, s);
    const info = viewer && sessions.peek().get(viewer.sid);
    if (info) viewer!.update(info);
    attached = null;
    attach();
    if (viewer && info) fitViewer(viewer);
  };
  rpc.onEvent = (event) => {
    switch (event.event) {
      case "session_upserted":
        sessions.value = new Map(sessions.peek()).set(event.data.id, event.data);
        noteSession(programScroll, event.data);
        if (viewer?.sid === event.data.id) viewer.update(event.data);
        break;
      case "session_removed": {
        const next = new Map(sessions.peek());
        next.delete(event.data.id);
        sessions.value = next;
        programScroll.delete(event.data.id);
        break;
      }
      case "channel_upserted":
        channels.value = new Map(channels.peek()).set(event.data.id, event.data);
        break;
      case "channel_removed": {
        const next = new Map(channels.peek());
        next.delete(event.data.id);
        channels.value = next;
        break;
      }
      case "notice":
        notify(event.data.text);
        break;
      case "attach_info":
        if (viewer?.sid === event.data.id) viewer.attachInfo(event.data);
        break;
      case "push_changed":
        pushChanged.value++;
        break;
    }
  };
  rpc.onBinary = (type, sid, payload) => {
    if (viewer?.sid === sid) viewer.receive(type, payload);
  };
  rpc.onClosed = async () => {
    attached = null;
    viewer?.disconnected();
    if (auth.peek() !== "unpaired") await checkDevice();
  };
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      stopRetrying();
      rpc.suspend();
    } else reconnect();
  });
  document.addEventListener("freeze", () => rpc.suspend());
  // Chrome's page lifecycle: a frozen page that comes back fires `resume`.
  document.addEventListener("resume", () => reconnect());
  setInterval(heartbeat, PING_EVERY_MS);
  addEventListener("offline", () => {
    online.value = false;
    rpc.suspend();
  });
  addEventListener("online", () => {
    online.value = true;
    reconnect();
  });
  const code = new URLSearchParams(location.hash.slice(1)).get("pair");
  if (code) pair(code);
  else reconnect();
}
