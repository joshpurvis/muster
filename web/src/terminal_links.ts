// Terminal links. xterm paints the underline, but we own both halves of a click:
// activating through xterm would already have sent the press to a mouse-tracking TUI.
import type { IBufferRange, IMarker, Terminal } from "@xterm/xterm";
import {
  editorPath, linkRanges, MAX_LINK, type MusterLink, parseMusterLink, type TerminalLink, terminalText, terminalUri,
} from "./links.ts";
import { isNative, openNativeLink } from "./native.ts";
import { rpc } from "./rpc.ts";

interface Found {
  resolved: string;
  is_dir: boolean;
  refusal?: string;
}

export interface LinkAction {
  openLabel: string;
  copyLabel: string;
  copy: string;
  open(): void;
}

// Per terminal. Cache misses too, so moving along a line of compiler output
// doesn't keep asking about the same paths. An in-flight lookup is shared.
function pathsFor(sid: number) {
  const cache = new Map<string, { until: number; hit: Found | null }>();
  const pending = new Map<string, Promise<Found | null>>();
  // Keep the exact destination in the tooltip usable while the pointer rests
  // on it. Leaving restores the normal TTL. Opening always checks the file again.
  let active: { path: string; hit?: Found | null } | null = null;
  const get = (path: string) => {
    if (active?.path === path && active.hit) return active.hit;
    const entry = cache.get(path);
    return entry && entry.until > Date.now() ? entry.hit : undefined;
  };
  function lookup(paths: string[]) {
    const missing = [...new Set(paths)].filter((p) => get(p) === undefined && !pending.has(p));
    for (let i = 0; i < missing.length; i += 64) {
      const batch = missing.slice(i, i + 64);
      const result = rpc.call<(Found | null)[]>("link.resolve", { id: sid, paths: batch });
      batch.forEach((p, index) => {
        pending.set(p, result.then((rows) => {
          const hit = rows[index] ?? null;
          if (cache.size >= 512) cache.delete(cache.keys().next().value!);
          cache.set(p, { hit, until: Date.now() + 3000 });
          return hit;
        }, () => null).finally(() => pending.delete(p)));
      });
    }
    return Promise.all(paths.map((p) => pending.get(p) ?? get(p) ?? null));
  }
  function hover(path: string, show: (hit: Found) => void) {
    const current = { path, hit: get(path) };
    active = current;
    if (current.hit) return show(current.hit);
    // xterm may reuse the row's link provider reply after our cache expired.
    void lookup([path]).then(([hit]) => {
      if (active !== current || !hit) return;
      current.hit = hit;
      show(hit);
    });
  }
  return { get, lookup, hover, leave() { active = null; } };
}

// Replay can redraw soft wraps as hard breaks at the previous width. A marker
// follows that history as it scrolls, so two short, live output lines (such
// as a list of files) don't get treated as fragments of the same path.
const replayEnd = new WeakMap<Terminal, IMarker>();
export function markReplayEnd(term: Terminal) {
  replayEnd.get(term)?.dispose();
  replayEnd.set(term, term.registerMarker(0));
}

/** Read the logical line across soft wraps, bounded by the longest URI.
 * Mask OSC labels, even for rejected schemes. A label cannot be a second link. */
function textLinks(term: Terminal, row: number) {
  const b = term.buffer.active;
  const cols = term.cols;
  const reach = Math.ceil(8192 / cols) + 1;
  let top = row;
  while (top > 0 && row - top < reach && b.getLine(top)?.isWrapped) top--;
  let bottom = row;
  while (bottom - row < reach && b.getLine(bottom + 1)?.isWrapped) bottom++;
  const cellsOf = (r: number) => {
    const line = b.getLine(r);
    const out: { chars: string; width: number }[] = [];
    for (let x = 0; x < cols; x++) {
      const c = line?.getCell(x);
      out.push({ chars: (c as any)?.extended?.urlId ? " " : c?.getChars() ?? "", width: c?.getWidth() ?? 1 });
    }
    return out;
  };
  let text = "";
  for (let r = top; r <= bottom; r++) text += b.getLine(r)?.translateToString(false) ?? "";
  if (!/[./]/.test(text)) return [];
  const cells: { chars: string; width: number }[] = [];
  for (let r = top; r <= bottom; r++) cells.push(...cellsOf(r));
  // The last row's trailing blanks go, so its last character meets the next row's text: an
  // address ending there may have been cut by a wrap the terminal no longer knows of (a replay
  // drawn at another width), and is then no link if that text would make it another one.
  while (cells.length > (bottom - top) * cols && !cells.at(-1)?.chars) cells.pop();
  const full = (r: number) => !!b.getLine(r)?.getCell(cols - 1)?.getChars();
  const before = top > 0 && (b.getLine(top)?.isWrapped || full(top - 1)) ? cellsOf(top - 1).at(-1)?.chars || " " : "";
  const mayContinue = full(bottom) || bottom < (replayEnd.get(term)?.line ?? -1);
  const next = mayContinue ? b.getLine(bottom + 1)?.translateToString(false, 0, MAX_LINK) ?? "" : "";
  return linkRanges(cells, cols, top, { before, next });
}

export function installLinks(
  term: Terminal, el: HTMLElement, sid: number,
  show: (link: MusterLink, sid: number) => void, error: (msg: string) => void,
) {
  const paths = pathsFor(sid);
  let hovered: { range: IBufferRange; uri: string } | null = null;
  const leave = () => {
    hovered = null;
    paths.leave();
    el.removeAttribute("title");
  };
  term.options.linkHandler = {
    allowNonHttpProtocols: true,
    activate() {},
    hover(_ev, uri, range) {
      hovered = { uri, range };
      const link = terminalUri(uri);
      if (!link) return;
      if (link.kind === "file") {
        // Don't present an unverified remote host's path as a local file.
        el.title = uri;
        void paths.lookup([uri]).then(([hit]) => {
          if (hovered?.uri === uri && hit) el.title = hit.resolved + link.suffix;
        });
      } else el.title = uri;
    },
    leave,
  };

  let request = 0;
  term.registerLinkProvider({
    provideLinks(y, callback) {
      const seq = ++request;
      const line = textLinks(term, y - 1).filter((l) => l.start.y <= y && l.end.y >= y);
      const links = line.map((range) => ({ range, link: terminalText(range.uri) }));
      const candidates = links.flatMap(({ link }) => link.kind === "path" ? [link.path] : []);
      const provide = () => {
        if (seq !== request) return;
        const found = links.flatMap(({ range, link }) => {
          if (link.kind === "path" && !paths.get(link.path)) return [];
          const hover = () => {
            if (link.kind === "path") paths.hover(link.path, (hit) => el.title = hit.resolved + link.suffix);
            else el.title = link.uri;
          };
          return [{ range, text: link.uri, activate() {}, hover, leave }];
        });
        callback(found.length ? found : undefined);
      };
      if (candidates.some((p) => paths.get(p) === undefined)) void paths.lookup(candidates).then(provide);
      else provide();
    },
  });

  function at(ev: MouseEvent): TerminalLink | null {
    const screen = el.querySelector(".xterm-screen")?.getBoundingClientRect();
    if (!screen?.width || !screen.height) return null;
    const x = Math.floor((ev.clientX - screen.left) * term.cols / screen.width);
    const y = Math.floor((ev.clientY - screen.top) * term.rows / screen.height);
    if (x < 0 || y < 0 || x >= term.cols || y >= term.rows) return null;
    const row = term.buffer.active.viewportY + y;
    const covers = ({ start, end }: IBufferRange) =>
      (start.y < row + 1 || start.y === row + 1 && start.x <= x + 1) &&
      (end.y > row + 1 || end.y === row + 1 && end.x >= x + 1);
    // xterm 6 exposes OSC 8 ids on CellData, but the service is private.
    // The pointer may never have moved, or the program may have redrawn under it.
    const cell = term.buffer.active.getLine(row)?.getCell(x) as any;
    const service = (term as any)._core?._oscLinkService;
    if (cell?.extended?.urlId && service?.getLinkData) {
      return terminalUri(service.getLinkData(cell.extended.urlId)?.uri ?? "");
    }
    if ((!service?.getLinkData || !cell?.extended) && hovered && covers(hovered.range)) {
      return terminalUri(hovered.uri);
    }
    const hit = textLinks(term, row).find(covers);
    return hit ? terminalText(hit.uri) : null;
  }

  async function open(link: TerminalLink, hit?: Found | null) {
    if (link.kind === "muster") return show(parseMusterLink(link.uri)!, sid);
    if (link.kind === "web" && !isNative) {
      globalThis.open(link.uri, "_blank", "noopener,noreferrer");
      return;
    }
    try {
      let target = link.kind === "web" ? new URL(link.uri).href : link.uri;
      // Native IPC is one-way. Surface refusals before handing off, including
      // executable editor targets. Only editors may name a file yet to be created.
      const path = "path" in link ? hit?.resolved ?? (link.kind === "file" ? link.uri : link.path)
        : link.kind === "app" ? editorPath(link.uri) : null;
      if (path) {
        const [current] = await rpc.call<(Found | null)[]>("link.resolve", { id: sid, paths: [path] });
        if (current?.refusal) return error(current.refusal);
        if ("path" in link) {
          if (!current) return error("File or folder not found: " + (hit?.resolved ?? link.path));
          target = current.resolved;
        }
      }
      if (!openNativeLink(target)) await rpc.call("link.open", { target });
    } catch (e) {
      error("Could not open link: " + (e instanceof Error ? e.message : String(e)));
    }
  }

  // Decide at press time. An unverified path belongs to xterm, as do the
  // second and third clicks that select a word or line.
  let pressed: { link: TerminalLink; hit?: Found } | null = null;
  // A press on a path that is no link (yet): the click stays xterm's and the program's. If it
  // ends where it began, look once more, and say why nothing opened instead of staying silent.
  let missed: { link: Extract<TerminalLink, { path: string }>; x: number; y: number } | null = null;
  const activates = (ev: MouseEvent) => ev.detail < 2 && !ev.shiftKey && !ev.altKey;
  el.addEventListener("mousedown", (ev) => {
    if (ev.button !== 0) return;
    pressed = null;
    missed = null;
    if (!activates(ev)) return;
    const link = at(ev);
    if (!link) return;
    const hit = link.kind === "path" ? paths.get(link.path) : undefined;
    if (link.kind === "path" && !hit) {
      // Only what reads as a path with a folder: a bare `notes.md` or `v1.2` is often just text.
      if (link.path.includes("/")) missed = { link, x: ev.clientX, y: ev.clientY };
      return;
    }
    ev.preventDefault();
    ev.stopPropagation();
    pressed = { link, hit: hit ?? undefined };
  }, true);
  el.addEventListener("mouseup", (ev) => {
    if (missed && ev.button === 0) {
      const { link, x, y } = missed;
      missed = null;
      const still = Math.abs(ev.clientX - x) < 4 && Math.abs(ev.clientY - y) < 4;
      if (still && activates(ev) && !term.hasSelection()) {
        void paths.lookup([link.path]).then(([hit]) => {
          if (hit) return open(link, hit);
          error("No file or folder found at " + link.path + " from this tab's folders or their worktrees.");
        });
      }
      return;
    }
    if (!pressed || ev.button !== 0) return;
    const { link, hit } = pressed;
    pressed = null;
    if (ev.detail >= 2) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (activates(ev) && at(ev)?.uri === link.uri) void open(link, hit);
  }, true);

  return async (ev: MouseEvent): Promise<LinkAction | null> => {
    const link = at(ev);
    if (!link) return null;
    const [hit] = "path" in link ? await paths.lookup([link.kind === "file" ? link.uri : link.path]) : [];
    if (link.kind === "path" && !hit) return null;
    return {
      openLabel: "path" in link ? hit?.is_dir ? "Open folder" : "Open file"
        : link.kind === "muster" ? "Open in Muster" : "Open link",
      copyLabel: hit ? "Copy full path" : "Copy link",
      copy: hit?.resolved ?? link.uri,
      open: () => void open(link, hit),
    };
  };
}
