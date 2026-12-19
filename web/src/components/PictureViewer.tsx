import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { svgFromDataUri, svgSize } from "../panels/apps/shared/zoom.ts";
import { pictureWidths } from "./picture_widths.ts";

interface Picture {
  caption: string;
  src?: string;
  message?: string;
  retry?: () => void;
  onError?: () => void;
  side?: "before" | "after";
}

interface ViewerProps {
  pictures: Picture[];
  index: number;
  segment?: ComponentChildren;
  description?: ComponentChildren;
  ariaLabel?: string;
  widthControl?: boolean;
  onStep: (direction: -1 | 1) => void;
  onClose: () => void;
}

/** The PR lightbox, also used by questions. The card supplies its own navigation order. */
export function PictureViewer({ pictures, index, segment, description, ariaLabel, widthControl, onStep, onClose }: ViewerProps) {
  const box = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const [area, setArea] = useState({ w: 0, h: 0 });
  const [natural, setNatural] = useState({ src: "", w: 0, h: 0, upscale: false });
  const [full, setFull] = useState(false);
  const { src, message, caption, side, retry, onError } = pictures[index];
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    box.current?.querySelector<HTMLElement>(".qv-lightbox-close")?.focus();
    // Questions restore focus after resolving which card and pane are still visible.
    if (!widthControl) return () => previous?.isConnected && previous.focus();
  }, []);
  useLayoutEffect(() => {
    const el = stage.current!;
    const measure = () => setArea({ w: el.offsetWidth, h: el.offsetHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  useLayoutEffect(() => {
    setFull(false);
    stage.current!.scrollTop = 0;
  }, [index, src]);
  const widths = pictureWidths(natural.w, natural.h, area.w, area.h, natural.upscale);
  const canZoom = !!widthControl && natural.src === src && widths.canZoom;
  const expanded = full && canZoom;
  useLayoutEffect(() => {
    // Removing the focused toggle sends focus to body. A fitted stage also loses its tab stop.
    if (widthControl && (document.activeElement === document.body || (!expanded && document.activeElement === stage.current))) {
      box.current?.querySelector<HTMLElement>(".qv-lightbox-close")?.focus();
    }
  }, [canZoom, expanded]);
  // Fit normally uses the original image CSS. A viewBox-only SVG can also grow to fill the question viewer.
  const imageWidth = expanded ? widths.full
    : widthControl && natural.src === src && natural.upscale ? widths.fit : undefined;
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); onClose(); }
    else if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
      e.preventDefault();
      onStep(e.key === "ArrowRight" ? 1 : -1);
    } else if (e.key === "Tab") {
      const all = [...(box.current?.querySelectorAll<HTMLElement>("button:not(:disabled), [tabindex='0']") ?? [])];
      const i = all.indexOf(document.activeElement as HTMLElement);
      e.preventDefault();
      all[(i + (e.shiftKey ? -1 : 1) + all.length) % all.length]?.focus();
    }
  };
  const stop = (e: Event) => e.stopPropagation();
  const count = `${index + 1} of ${pictures.length}`;
  const sideLabel = side === "before" ? "Before" : "After";
  return (
    <div class="qv-lightbox pm-lightbox" role="dialog" aria-modal="true" aria-label={ariaLabel ?? caption}
      ref={box} tabIndex={widthControl ? -1 : undefined} onClick={onClose} onKeyDown={onKey}>
      <div class="pm-box-bar" onClick={stop}>
        {segment}
        <span class="pm-box-text">{description ?? (side ? `${sideLabel} · ${count}` : count)}</span>
      </div>
      <div class={expanded ? "pm-zoomed full-width" : "pm-zoomed"} ref={stage}
        tabIndex={expanded ? 0 : undefined} aria-label={expanded ? "Scroll picture" : undefined}>
        {src
          ? <img key={src} src={src} alt={caption} onError={onError} class={canZoom && !expanded ? "can-zoom" : undefined}
            style={imageWidth === undefined ? undefined : { width: imageWidth }}
            onLoad={(e) => {
              const img = e.currentTarget;
              const svg = svgSize(svgFromDataUri(src) ?? "");
              setNatural({ src, w: svg?.w ?? img.naturalWidth, h: svg?.h ?? img.naturalHeight, upscale: svg?.sized === false });
            }}
            onMouseDown={widthControl ? (e) => e.preventDefault() : undefined}
            onClick={canZoom ? (e) => { stop(e); setFull(!expanded); } : stop} />
          : <div class="qv-shot-missing" onClick={stop}>{message ?? "Loading the picture…"}
            {message && retry && <button type="button" class="qv-btn" onClick={retry}>Retry</button>}</div>}
      </div>
      <div class="pm-box-bar" onClick={stop}>
        <span class="pm-box-text pm-cap">{caption}</span>
      </div>
      <div class="pm-box-bar" onClick={stop}>
        <button type="button" class="qv-btn" onClick={() => onStep(-1)}>‹ Previous</button>
        <button type="button" class="qv-btn" onClick={() => onStep(1)}>Next ›</button>
        {canZoom && <button type="button" class="qv-btn picture-toggle" onClick={() => setFull(!expanded)}>
          {expanded ? "Fit" : "Full width"}</button>}
        <button type="button" class="qv-btn qv-lightbox-close" onClick={onClose}>Close (Esc)</button>
      </div>
    </div>
  );
}
