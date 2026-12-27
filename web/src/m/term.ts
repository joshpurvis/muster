import { Terminal } from "@xterm/xterm";
import { Unicode11Addon } from "@xterm/addon-unicode11";
// UMD build on purpose; see web/src/terms.ts.
import { ImageAddon } from "@xterm/addon-image/lib/addon-image.js";
import { FRAME_OUTPUT, FRAME_REPLAY } from "../rpc.ts";
import type { SessionInfo } from "../types.ts";
import {
  type AttachInfo,
  bufferText,
  type Cell,
  FONT_FAMILY,
  noteBusy,
  noteWheel,
  phoneGrid,
  programAtLatest,
  type ProgramScroll,
  programScrollFor,
  programScrolls,
  repeatBytes,
  ReplayCursor,
  returnNotches,
  scrollPosition,
  sessionBusy,
  type Since,
  splitPan,
  wheelReport,
  wheelSteps,
} from "./logic.ts";
import { programScroll } from "./store.ts";

export function cellSize(fontSize: number, term?: Terminal): Cell {
  const cell = (term as any)?._core?._renderService?.dimensions?.css?.cell;
  if (cell?.width > 0 && cell?.height > 0) return cell;
  const ctx = document.createElement("canvas").getContext("2d");
  if (ctx) ctx.font = `${fontSize}px ${FONT_FAMILY}`;
  return { width: ctx?.measureText("W").width || fontSize * 0.6, height: Math.ceil(fontSize * 1.2) * 1.15 };
}

function theme() {
  const css = getComputedStyle(document.documentElement);
  const color = (key: string) => css.getPropertyValue(key).trim();
  const result: Record<string, string> = {
    background: color("--term-bg"),
    foreground: color("--term-fg"),
    cursor: color("--accent"),
    // No selectionInactiveBackground: this terminal never takes focus (docs/ANDROID.md), so the muted
    // colour would always win.
    selectionBackground: color("--term-selection"),
    selectionForeground: color("--selection-fg"),
  };
  const ansi = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "brightBlack",
    "brightRed",
    "brightGreen",
    "brightYellow",
    "brightBlue",
    "brightMagenta",
    "brightCyan",
    "brightWhite",
  ];
  ansi.forEach((name, i) => result[name] = color(`--ansi-${i}`));
  return result;
}

export class PhoneTerminal {
  readonly term: Terminal;
  private queue: Uint8Array[] = [];
  private cursor = new ReplayCursor();
  private raf = 0;
  private momentum = 0;
  private panX = 0;
  private fitWidth = false;
  private manualZoom = false;
  private scrollVersion = 0;
  private panY = 0;
  private scrollRemainder = 0;
  private disposed = false;
  private selecting = false;
  private pinned = true;
  private program: ProgramScroll;
  private wheelRemainder = 0;
  /** Until the first replay is parsed the buffer isn't the program's yet: keep `program`. */
  private replaying = true;
  private info: SessionInfo;
  private observer: ResizeObserver;
  private media = matchMedia("(prefers-color-scheme: light)");
  private events = new AbortController();
  private onTheme = () => this.term.options.theme = theme();

  constructor(
    readonly sid: number,
    private host: HTMLElement,
    private surface: HTMLElement,
    info: SessionInfo,
    fontSize: number,
    private closedHeight: () => number,
    private onBottom: (bottom: boolean) => void,
    private onFont: (size: number) => void,
    /** Sends input bytes to the session; false when this device may not or it's offline. */
    private scrollProgram: (data: Uint8Array) => boolean,
  ) {
    this.info = info;
    this.program = programScrollFor(programScroll, info);
    this.term = new Terminal({
      cols: info.cols,
      rows: info.rows,
      allowProposedApi: true,
      disableStdin: true,
      fontFamily: FONT_FAMILY,
      fontSize,
      lineHeight: 1.15,
      scrollback: 10000,
      cursorBlink: false,
      drawBoldTextInBrightColors: false,
      theme: theme(),
    });
    this.term.loadAddon(new Unicode11Addon());
    this.term.unicode.activeVersion = "11";
    // Read-only view: the addon's query answers go nowhere, since nothing sends onData.
    try {
      // The mobile CSP blocks the SIXEL decoder's WebAssembly. Keep inline images.
      this.term.loadAddon(new ImageAddon({ sixelSupport: false, storageLimit: 32, pixelLimit: 2048 * 2048 }));
    } catch (err) {
      console.error("image addon failed to load", err);
    }
    this.term.open(host);
    const textarea = this.term.textarea!;
    textarea.readOnly = true;
    textarea.setAttribute("inputmode", "none");
    textarea.tabIndex = -1;
    this.term.attachCustomKeyEventHandler(() => false);
    // Render after writes and explicit scrolls, never mid-parse on xterm scroll events.
    this.observer = new ResizeObserver(() => {
      if (this.selecting) return;
      if (this.pinned) {
        this.end();
        return;
      }
      this.panY = Math.min(this.panY, this.maxPan());
      this.render();
    });
    this.observer.observe(surface);
    this.media.addEventListener("change", this.onTheme);
    this.installTouch();
    this.render();
  }

  private rawCell() {
    return cellSize(this.term.options.fontSize!, this.term);
  }
  // Only shrink automatically to a readable size. Beyond that, leave
  // the overflow for panning. Explicit zoom controls the displayed size.
  private scale() {
    const width = this.surface.clientWidth;
    if (!this.fitWidth || this.manualZoom || !width) return 1;
    const fit = width / (this.term.cols * this.rawCell().width);
    return Math.min(1, Math.max(9 / this.term.options.fontSize!, fit));
  }
  private cell() {
    const { width, height } = this.rawCell();
    const scale = this.scale();
    return { width: width * scale, height: height * scale };
  }
  private maxPan() {
    return Math.max(0, this.term.rows * this.cell().height - this.surface.clientHeight);
  }
  private atBottom() {
    const b = this.term.buffer.active;
    return b.viewportY >= b.baseY && this.panY >= this.maxPan() - 1 && programAtLatest(this.program);
  }
  private programScrolls() {
    return programScrolls(this.term.buffer.active.type, this.term.modes.mouseTrackingMode);
  }
  /** Scroll by `delta` px (negative = older). The normal screen scrolls its own scrollback; a
   * full-screen program that tracks the mouse (Claude Code) has none, so past the edge of the
   * screen the drag becomes mouse-wheel reports at `at`, and the program scrolls its history. */
  private scrollBy(delta: number, at: { x: number; y: number }) {
    if (!this.programScrolls()) {
      this.scrollTo(this.position() + delta);
      return;
    }
    const split = splitPan(delta, this.panY, this.maxPan());
    this.panY = split.pan;
    this.scrollRemainder = 0;
    const steps = wheelSteps(split.rest, this.wheelRemainder, this.cell().height);
    this.wheelRemainder = steps.remainder;
    if (steps.count && !this.wheel(steps.count, this.cellAt(at))) this.wheelRemainder = 0;
    this.render();
  }
  /** The 1-based terminal cell under client point `at`. */
  private cellAt(at: { x: number; y: number }) {
    const cell = this.cell();
    const rect = this.surface.getBoundingClientRect();
    const clamp = (n: number, max: number) => Math.max(1, Math.min(max, n));
    return {
      col: clamp(Math.floor((at.x - rect.left + this.panX) / cell.width) + 1, this.term.cols),
      row: clamp(Math.floor((at.y - rect.top + this.panY) / cell.height) + 1, this.term.rows),
    };
  }
  /** Send |count| wheel notches, up when negative, at `at`. True when sent. */
  private wheel(count: number, at: { col: number; row: number }) {
    const encoding = (this.term as any)._core?.coreMouseService?.activeEncoding ?? "SGR";
    const report = wheelReport(count < 0, at.col, at.row, encoding, this.rawCell());
    if (!report || !this.scrollProgram(repeatBytes(report, Math.abs(count)))) return false;
    noteWheel(this.program, count, at, sessionBusy(this.info));
    return true;
  }
  private position() {
    return this.term.buffer.active.viewportY * this.cell().height + this.panY + this.scrollRemainder;
  }
  private scrollTo(position: number) {
    const b = this.term.buffer.active;
    const h = this.cell().height;
    const target = scrollPosition(position, b.baseY, h, this.maxPan());
    this.panY = target.pan;
    this.scrollRemainder = target.remainder;
    this.scrollVersion++;
    if (target.row !== b.viewportY) this.term.scrollToLine(target.row);
    this.render();
  }
  private render() {
    if (this.disposed) return;
    const cell = this.cell();
    this.panX = Math.max(0, Math.min(this.panX, this.term.cols * cell.width - this.surface.clientWidth));
    const width = `${Math.ceil(this.term.cols * this.rawCell().width)}px`;
    const x = Math.round(this.panX), y = Math.round(this.panY), scale = this.scale();
    const transform = x || y || scale !== 1 ? `translate3d(${-x}px, ${-y}px, 0px) scale(${scale})` : "none";
    if (this.host.style.width !== width) this.host.style.width = width;
    if (this.host.style.transform !== transform) this.host.style.transform = transform;
    if (!this.replaying && !this.programScrolls()) this.forgetProgram();
    const bottom = this.atBottom();
    if (bottom !== this.pinned) {
      this.pinned = bottom;
      this.onBottom(bottom);
    }
  }
  private forgetProgram() {
    Object.assign(this.program, { back: 0, behind: false, at: null });
    this.wheelRemainder = 0;
  }
  /** "Latest output": also brings a full-screen program this view scrolled back to its newest
   * line, where the scroll happened (a tmux pane, say): the notches sent up, more if the agent
   * was busy meanwhile (a program stops at its bottom). If that can't be sent (offline), or the
   * replay that says what's on screen hasn't arrived yet, the program stays marked. */
  bottom() {
    cancelAnimationFrame(this.momentum);
    const p = this.program;
    if (this.replaying) {
      // Not yet known whether the program is in front: send nothing, forget nothing.
    } else if (!programAtLatest(p) && this.programScrolls()) {
      const rect = this.surface.getBoundingClientRect();
      const at = p.at ?? this.cellAt({ x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 });
      if (this.wheel(Math.max(1, returnNotches(p, this.term.rows, this.info.kind)), at)) {
        this.forgetProgram();
      }
    } else {
      this.forgetProgram();
    }
    this.end();
  }
  private end() {
    this.scrollTo(Infinity);
  }
  grid() {
    // The touch surface is hidden during text selection. The viewport stays mounted.
    const height = this.closedHeight();
    return height > 0 ? phoneGrid(this.host.parentElement!.clientWidth, height, this.rawCell()) : null;
  }
  update(info: SessionInfo) {
    this.info = info;
    // A restarted session's new process starts with no saved scroll.
    this.program = programScrollFor(programScroll, info);
    noteBusy(this.program, sessionBusy(info));
    if (info.cols === this.term.cols && info.rows === this.term.rows) return;
    const pinned = this.pinned;
    this.scrollVersion++;
    if (info.cols !== this.term.cols) this.manualZoom = false;
    this.term.resize(info.cols, info.rows);
    if (pinned) this.end();
    else this.render();
  }
  configure(size: number, mode: "follow" | "keep") {
    const pinned = this.pinned;
    this.scrollVersion++;
    this.fitWidth = mode === "follow";
    if (size !== this.term.options.fontSize) {
      this.manualZoom = true;
      this.term.options.fontSize = size;
    } else if (!this.fitWidth) {
      this.manualZoom = false;
    }
    if (pinned) this.end();
    else this.render();
  }
  select(active: boolean) {
    this.selecting = active;
    this.scrollVersion++;
    cancelAnimationFrame(this.momentum);
  }
  snapshot() {
    const buffer = this.term.buffer.active;
    const all = bufferText(buffer);
    const first = Math.min(buffer.length - 1, buffer.viewportY + Math.floor(this.panY / this.cell().height));
    const last = first + Math.ceil(this.surface.clientHeight / this.cell().height);
    return {
      ...all,
      offset: all.offsets[first] ?? 0,
      screen: bufferText(buffer, first, last).text,
      cell: this.rawCell(),
    };
  }
  /** `attach_info` for this session: says what the next replay frame is. */
  attachInfo(info: AttachInfo) {
    this.cursor.info(info);
  }
  /** The connection ended (see `ReplayCursor.disconnected`). */
  disconnected() {
    this.cursor.disconnected();
  }
  /** Where this terminal stands, for reattaching with only the bytes it missed. */
  since(): Since | null {
    return this.cursor.since();
  }
  receive(type: number, payload: Uint8Array) {
    // Live output, or a delta replay: the live output this terminal missed while detached,
    // appended so the terminal (and a normal screen's scrollback) stays as it was.
    const append = type === FRAME_OUTPUT || (type === FRAME_REPLAY && this.cursor.replay());
    if (type === FRAME_OUTPUT) this.cursor.output(payload.length);
    if (append) {
      this.queue.push(payload.slice());
      if (!this.raf) this.raf = requestAnimationFrame(() => this.flush());
    } else if (type === FRAME_REPLAY) {
      cancelAnimationFrame(this.raf);
      this.raf = 0;
      this.queue = [];
      // A program scrolled back stays so across a reattach: keep `program` until it's parsed.
      this.replaying = true;
      this.term.write("\x1bc");
      this.term.write(payload.slice(), () => {
        this.replaying = false;
        if (!this.disposed) this.end();
      });
    }
  }
  private flush() {
    this.raf = 0;
    if (this.disposed || !this.queue.length) return;
    // xterm keeps its own scrollback anchored, including when old rows
    // expire. Only a pan within the last screen looks pinned to xterm.
    const b = this.term.buffer.active;
    const anchor = b.type === "normal" && !this.pinned && b.viewportY === b.baseY
      ? this.position() : null;
    const version = this.scrollVersion;
    const data = new Uint8Array(this.queue.reduce((n, p) => n + p.length, 0));
    let offset = 0;
    for (const part of this.queue) {
      data.set(part, offset);
      offset += part.length;
    }
    this.queue = [];
    this.term.write(data, () => {
      if (this.disposed) return;
      if (anchor !== null && version === this.scrollVersion && this.term.buffer.active.type === "normal") {
        this.scrollTo(anchor);
      } else {
        this.render();
      }
    });
  }

  private installTouch() {
    const points = new Map<number, { x: number; y: number }>();
    let last = { x: 0, y: 0 }, axis = "", velocity = 0, time = 0, distance = 0, font = 11;
    const spacing = () => {
      const [a, b] = [...points.values()];
      return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0;
    };
    const options = { signal: this.events.signal };
    this.surface.addEventListener("pointerdown", (e) => {
      if (this.selecting) return;
      e.preventDefault();
      cancelAnimationFrame(this.momentum);
      this.surface.setPointerCapture(e.pointerId);
      points.set(e.pointerId, { x: e.clientX, y: e.clientY });
      last = { x: e.clientX, y: e.clientY };
      axis = "";
      velocity = 0;
      time = e.timeStamp;
      if (points.size === 2) {
        distance = spacing();
        font = this.term.options.fontSize! * this.scale();
      }
    }, options);
    this.surface.addEventListener("pointermove", (e) => {
      if (!points.has(e.pointerId)) return;
      const point = { x: e.clientX, y: e.clientY };
      points.set(e.pointerId, point);
      if (points.size >= 2) {
        const size = Math.max(7, Math.min(20, Math.round(font * spacing() / Math.max(1, distance) * 2) / 2));
        if (size === this.term.options.fontSize && !this.manualZoom) {
          // A pinch from 9 displayed pixels back to the stored size need
          // not change the preference. It still cancels the local fit.
          this.manualZoom = true;
          this.render();
        }
        this.onFont(size);
      } else {
        const dx = last.x - point.x, dy = last.y - point.y;
        if (!axis) {
          // Accumulate small moves from touch-down. A little sideways drift
          // should never lock out vertical scroll on a fitted terminal.
          if (Math.hypot(dx, dy) < 6) return;
          const wide = this.term.cols * this.cell().width > this.surface.clientWidth + 1;
          axis = wide && Math.abs(dx) > Math.abs(dy) * 1.3 ? "x" : "y";
        }
        if (axis === "x") {
          this.panX += dx;
          this.render();
        } else if (axis === "y") {
          this.scrollBy(dy, point);
          velocity = dy / Math.max(8, e.timeStamp - time);
        }
      }
      last = point;
      time = e.timeStamp;
    }, options);
    const end = (e: PointerEvent) => {
      points.delete(e.pointerId);
      if (points.size) {
        last = [...points.values()][0];
        axis = "";
        velocity = 0;
        return;
      }
      if (e.type === "pointercancel" || axis !== "y" || e.timeStamp - time > 100) return;
      let previous = performance.now();
      const step = (now: number) => {
        const dt = Math.max(0, Math.min(32, now - previous));
        previous = now;
        this.scrollBy(velocity * dt, last);
        velocity *= Math.pow(0.94, dt / 16);
        if (Math.abs(velocity) > 0.02) this.momentum = requestAnimationFrame(step);
      };
      this.momentum = requestAnimationFrame(step);
    };
    this.surface.addEventListener("pointerup", end, options);
    this.surface.addEventListener("pointercancel", end, options);
    this.surface.addEventListener("wheel", (e) => {
      e.preventDefault();
      cancelAnimationFrame(this.momentum);
      this.scrollBy(e.deltaY, { x: e.clientX, y: e.clientY });
    }, { ...options, passive: false });
  }
  dispose() {
    this.disposed = true;
    cancelAnimationFrame(this.raf);
    cancelAnimationFrame(this.momentum);
    this.events.abort();
    this.observer.disconnect();
    this.media.removeEventListener("change", this.onTheme);
    this.term.dispose();
  }
}
