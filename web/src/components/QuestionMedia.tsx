import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { pictures } from "../questions.ts";
import { rpc } from "../rpc.ts";
import type { QuestionChoice } from "../types.ts";
import { PictureViewer } from "./PictureViewer.tsx";

export type ImageState = { src?: string; message?: string; onError?: () => void; retry?: () => void };

// Only mounted previews retain their displayed images outside the LRU. Navigating
// away detaches pending requests, and navigating back retries any failures.
export function useQuestionPictures(id: number | undefined, start: number, count: number) {
  const [images, setImages] = useState<ImageState[]>([]);
  useLayoutEffect(() => {
    let live = true;
    setImages([]);
    if (id == null) return;
    for (let i = 0; i < count; i++) {
      const index = start + i;
      const update = (image: ImageState) => {
        if (!live) return;
        setImages((old) => {
          const next = old.slice();
          next[i] = image;
          return next;
        });
      };
      const retry = () => {
        update({});
        pictures.load(id, index).then((src) => {
          update({
            src,
            onError: () => {
              pictures.invalidate(id, index, src);
              update({ message: "Picture could not be decoded.", retry });
            },
          });
        }).catch(() => update({ message: "Picture unavailable.", retry }));
      };
      retry();
    }
    return () => {
      live = false;
    };
  }, [id, start, count]);
  return images;
}

export function SlideStack({ id, start, slides }: {
  id: number;
  start: number;
  slides: NonNullable<QuestionChoice["pictures"]>;
}) {
  const [index, setIndex] = useState(0);
  const [zoom, setZoom] = useState(false);
  const step = (by: number) => setIndex((i) => (i + by + slides.length) % slides.length);
  const [image] = useQuestionPictures(id, start + index, 1);
  const current = { ...slides[index], ...image };
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    if (zoom) dialog.current?.showModal();
    else dialog.current?.close();
  }, [zoom]);
  return (
    <>
      <figure
        class="qv-preview"
        onKeyDown={(e) => {
          if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
          e.preventDefault();
          e.stopPropagation();
          step(e.key === "ArrowLeft" ? -1 : 1);
        }}
      >
        {current.message
          ? (
            <div class="qv-slide qv-missing" role="status">
              {current.message}
              <button type="button" class="qv-btn" onClick={current.retry}>Retry</button>
            </div>
          )
          : (
            <button
              type="button"
              class="qv-slide"
              aria-disabled={!current.src}
              aria-label={"Zoom " + current.caption}
              onClick={() => current.src && setZoom(true)}
            >
              {current.src
                ? <img key={index} src={current.src} alt={current.caption} onError={current.onError} />
                : "Loading…"}
            </button>
          )}
        <figcaption aria-live="polite">{current.caption}</figcaption>
        {slides.length > 1 && (
          <div class="qv-slide-nav">
            <button type="button" aria-label="Previous slide" onClick={() => step(-1)}>‹ Prev</button>
            <span class="qv-dots">
              {slides.map((_, i) => (
                <button
                  key={i}
                  type="button"
                  aria-label={`Slide ${i + 1}`}
                  aria-pressed={index === i}
                  onClick={() => setIndex(i)}
                />
              ))}
            </span>
            <span aria-live="polite">{index + 1} / {slides.length}</span>
            <button type="button" aria-label="Next slide" onClick={() => step(1)}>Next ›</button>
          </div>
        )}
      </figure>
      <dialog
        ref={dialog}
        class="qv-slide-dialog"
        aria-label={current.caption}
        onClose={() => setZoom(false)}
      >
        {zoom && (
          <PictureViewer
            pictures={slides.map((s, i) => i === index ? current : s)}
            index={index}
            onStep={step}
            onClose={() => setZoom(false)}
          />
        )}
      </dialog>
    </>
  );
}

export function QuestionClip({ id, index, clip }: {
  id: number;
  index: number;
  clip: NonNullable<QuestionChoice["video"]>;
}) {
  const [url, setUrl] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [request, setRequest] = useState(0);
  const modal = useRef<HTMLDialogElement>(null);
  const player = useRef<HTMLVideoElement>(null);
  const position = useRef(0);
  const resume = useRef(false);
  const muted = useRef(false);
  const retried = useRef(false);
  useEffect(() => {
    let live = true;
    rpc.call<{ url: string }>("card.video", { kind: "question", id, index })
      .then((result) => {
        if (live) setUrl(result.url);
      })
      .catch(() => {
        if (live) setFailed(true);
      });
    return () => {
      live = false;
    };
  }, [id, index, request]);

  const remember = (el: HTMLVideoElement) => {
    muted.current = el.muted;
    if (el.readyState || el.currentTime > 0) position.current = el.currentTime;
  };
  const changeSize = (open: boolean) => {
    const el = player.current;
    if (el) {
      remember(el);
      resume.current = !el.paused;
      el.pause();
    }
    setExpanded(open);
    if (open) modal.current?.showModal();
  };
  const refresh = () => {
    setFailed(false);
    setUrl(undefined);
    setRequest((n) => n + 1);
  };
  const video = failed
    ? (
      <div role="status" class="qv-slide qv-missing">
        Clip unavailable. Check the connection or video format.
        <button
          type="button"
          class="qv-btn"
          onClick={() => {
            retried.current = false;
            refresh();
          }}
        >
          Retry
        </button>
      </div>
    )
    : !url
    ? <div class="qv-slide qv-missing" role="status">Loading clip…</div>
    : (
      <video
        key={url}
        controls
        playsInline
        preload="metadata"
        ref={player}
        src={url}
        aria-label={clip.caption}
        onTimeUpdate={(e) => {
          if (player.current === e.currentTarget && !e.currentTarget.error) remember(e.currentTarget);
        }}
        onLoadedMetadata={(e) => {
          const el = e.currentTarget;
          if (muted.current) el.muted = true;
          if (position.current) el.currentTime = position.current;
          if (resume.current) void el.play().catch(() => {});
        }}
        onPlay={() => {
          resume.current = true;
        }}
        onPause={(e) => {
          // A pause queued by the old player must not stop its replacement.
          if (player.current === e.currentTarget && !e.currentTarget.error) resume.current = false;
        }}
        onError={(e) => {
          remember(e.currentTarget);
          if (retried.current) {
            setFailed(true);
            return;
          }
          retried.current = true;
          refresh();
        }}
      />
    );
  return (
    <figure class="qv-preview">
      {!expanded && video}
      <figcaption>{clip.caption}</figcaption>
      <div class="qv-slide-nav">
        <span>{clip.duration_s != null ? `${clip.duration_s} s clip` : "Video"}</span>
        <button type="button" disabled={!url || failed} onClick={() => changeSize(true)}>Expand ↗</button>
      </div>
      <dialog class="qv-clip-dialog" ref={modal} aria-label={clip.caption} onClose={() => changeSize(false)}>
        {expanded && video}
        <div class="qv-slide-nav">
          {clip.caption}
          <button type="button" onClick={() => modal.current?.close()}>Close</button>
        </div>
      </dialog>
    </figure>
  );
}
