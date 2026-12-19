import { useCallback, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { SessionInfo } from "../types.ts";
import { Composer } from "./Composer.tsx";
import {
  bindTerminal,
  closeSession,
  fitViewer,
  markOpened,
  notify,
  prefs,
  scrollProgram,
  setPrefs,
} from "./store.ts";
import { SessionTitle } from "./SessionActions.tsx";
import { PhoneTerminal } from "./term.ts";
import { Icon, Settings, StateDot } from "./ui.tsx";
import { clearAlert } from "./alerts.ts";

export function SessionView({ session: s }: { session: SessionInfo }) {
  const stage = useRef<HTMLDivElement>(null);
  const host = useRef<HTMLDivElement>(null);
  const surface = useRef<HTMLDivElement>(null);
  const pre = useRef<HTMLPreElement>(null);
  const terminal = useRef<PhoneTerminal | null>(null);
  const closedHeights = useRef(new Map<number, number>());
  const deferred = useRef<{ width: number; height: number } | null>(null);
  const [bottom, setBottom] = useState(true);
  const [snapshot, setSnapshot] = useState<ReturnType<PhoneTerminal["snapshot"]> | null>(null);
  const { fontSize, termSize } = prefs.value;
  const onHeight = useCallback((height: number) => {
    stage.current?.style.setProperty("--composer-height", `${height + 16}px`);
  }, []);
  useLayoutEffect(() => {
    const el = stage.current!;
    const term = new PhoneTerminal(
      s.id,
      host.current!,
      surface.current!,
      s,
      prefs.peek().fontSize,
      () =>
        (closedHeights.current.get(el.clientWidth) ?? 0) - 8 -
        parseFloat(getComputedStyle(el.querySelector(".composer-wrap")!).paddingBottom),
      setBottom,
      (size) => setPrefs({ fontSize: size }),
      (data) => scrollProgram(s.id, data),
    );
    terminal.current = term;
    bindTerminal(term);
    markOpened(s);
    clearAlert(s.id);
    return () => {
      bindTerminal(null);
      term.dispose();
      terminal.current = null;
    };
  }, [s.id]);
  // Watch the stage, not the composer or xterm. The keyboard and a growing
  // draft shrink the visible area without changing the remote grid.
  const lastWidth = useRef(0);
  useLayoutEffect(() => {
    const el = stage.current!;
    const term = terminal.current!;
    term.configure(fontSize, termSize);
    let timer = 0;
    const measure = (force = false) => {
      const width = el.clientWidth, height = el.clientHeight;
      if (!width || !height) return;
      const known = closedHeights.current.get(width);
      const rotated = lastWidth.current !== width;
      lastWidth.current = width;
      // A first visit to this orientation with the IME up has no valid
      // height yet. Android can dismiss it without blurring the textarea.
      if (!known && el.querySelector(".composer textarea:focus")) {
        const waiting = deferred.current;
        if (waiting?.width !== width || height <= waiting.height) {
          deferred.current = { width, height };
          clearTimeout(timer);
          return;
        }
      }
      deferred.current = null;
      if (!force && !rotated && known && height <= known) return;
      closedHeights.current.set(width, Math.max(known ?? 0, height));
      clearTimeout(timer);
      timer = setTimeout(() => fitViewer(term), 140);
    };
    measure(true);
    const ro = new ResizeObserver(() => measure());
    ro.observe(el);
    const onBlur = () => {
      if (deferred.current) measure();
    };
    el.addEventListener("focusout", onBlur);
    return () => {
      el.removeEventListener("focusout", onBlur);
      ro.disconnect();
      clearTimeout(timer);
    };
  }, [s.id, fontSize, termSize]);
  useLayoutEffect(() => {
    const el = pre.current;
    if (!snapshot || !el?.firstChild) return;
    const range = document.createRange();
    range.setStart(el.firstChild, Math.min(snapshot.offset, snapshot.text.length));
    range.collapse(true);
    el.scrollTop = range.getBoundingClientRect().top - el.getBoundingClientRect().top;
  }, [snapshot]);
  const toggleSelect = () => {
    const active = !snapshot;
    (document.activeElement as HTMLElement)?.blur();
    terminal.current?.select(active);
    setSnapshot(active ? terminal.current?.snapshot() ?? null : null);
  };
  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      notify("Copied");
    } catch {
      notify("Could not copy. Long-press the text to select and copy.");
    }
  };
  return (
    <main class="session-screen">
      <header class="topbar session-header">
        <button type="button" class="icon-button" aria-label="Back to sessions" onClick={closeSession}>
          <Icon name="back" />
        </button>
        <StateDot state={s.state} />
        <SessionTitle session={s} />
        <button
          type="button"
          class={`select-toggle ${snapshot ? "active" : ""}`}
          aria-pressed={!!snapshot}
          onClick={toggleSelect}
        >
          {snapshot ? "Done" : "Select"}
        </button>
        <Settings />
      </header>
      {snapshot && (
        <div class="selection-tools">
          <span>Output paused</span>
          <button type="button" onClick={() => copy(snapshot.screen)}>Copy screen</button>
          <button type="button" onClick={() => copy(snapshot.text)}>Copy all</button>
        </div>
      )}
      <div class={`terminal-stage ${snapshot ? "selecting" : ""}`} ref={stage}>
        <div class="terminal-viewport" aria-hidden={!!snapshot}>
          <div class="phone-terminal" ref={host} />
        </div>
        <div
          class="touch-surface"
          ref={surface}
          role="region"
          aria-label="Terminal output. Drag to scroll, pinch to change font size. Use Select to copy."
          style={{ display: snapshot ? "none" : undefined }}
        />
        {snapshot && (
          <pre class="selection-text" ref={pre} style={{ fontSize, lineHeight: `${snapshot.cell.height}px` }}>
            {snapshot.text}
          </pre>
        )}
        {!snapshot && !bottom && (
          <button
            type="button"
            class="jump-bottom"
            onClick={() => terminal.current?.bottom()}
          >
            <Icon name="down" />Latest output
          </button>
        )}
        <div style={{ display: snapshot ? "none" : undefined }}>
          <Composer key={s.id} session={s} onHeight={onHeight} />
        </div>
      </div>
    </main>
  );
}
