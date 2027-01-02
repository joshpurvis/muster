import { useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "preact/hooks";
import { allItems, clock, fetchItem, withCardWriter } from "../cards.ts";
import { completionLabel, deadline, type Item, projectColor, shownQuestionOption, span } from "../cards_model.ts";
import { parseCardTab } from "../layout/tree.ts";
import { rpc } from "../rpc.ts";
import { checkPrAgain, githubTitle, REFRESH_EVERY_MS, refreshPrs, resultIssues, stillWaits } from "../prs.ts";
import { draftFor, drafts, notDelivered } from "../questions.ts";
import { canResumeFromCard } from "../schedules.ts";
import { schedules, toast } from "../state.ts";
import { startCard } from "../actions.ts";
import { copyText } from "../util.ts";
import { IconCheck, IconClock, IconCopy, IconExternal, IconPanel } from "../icons.tsx";
import { CardCtx, CardPeek } from "./CardPeek.tsx";
import { closePeek } from "../card_peek.ts";
import { CardReminder, QuickActions, SymbolIcon, update } from "./ActionRail.tsx";
import {
  AnswerActions,
  Answered,
  Answering,
  Candidates,
  LinkedText,
  MatrixBand,
  MatrixRow,
  MatrixTable,
  openLink,
  QuestionMatrix,
} from "./QuestionsView.tsx";
import { RewriteDetails, RewriteLine } from "./CardRewrite.tsx";
import { Dock } from "./PrsView.tsx";
import { type ImageState, QuestionClip, useQuestionPictures } from "./QuestionMedia.tsx";
import { PictureViewer } from "./PictureViewer.tsx";
import type { ActionStep, CopyItem } from "../types.ts";

function CopyButton({ b }: { b: CopyItem }) {
  const [copied, set] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => set(false), 1800);
    return () => clearTimeout(id);
  }, [copied]);
  return (
    <button
      type="button"
      class={"cbtn" + (copied ? " done" : "")}
      aria-label={(copied ? "Copied " : "Copy ") + b.label}
      onClick={async () => {
        if (await copyText(b.text)) set(true);
        else toast("error", "Select the text and press Ctrl+C to copy it.");
      }}
    >
      {copied ? <IconCheck size={12} /> : <IconCopy size={12} />}
      <span role="status">{copied ? "Copied" : "Copy"}</span>
    </button>
  );
}

function CopyBlock({ b }: { b: CopyItem }) {
  return (
    <div class="copy">
      <div class="copy-h">
        <b>{b.label}</b>
        {b.hint}
        <span class="sp" />
        <CopyButton b={b} />
      </div>
      <div class={"copy-b" + (b.mono ? " mono" : "")}>{b.text}</div>
    </div>
  );
}

function LinkButtons({ links }: { links: NonNullable<ActionStep["links"]> }) {
  const card = useContext(CardCtx);
  return (
    <div class="card-links">
      {links.map((l, i) => (
        <button
          type="button"
          key={i + l.url}
          class="btn sm"
          data-tip={l.url}
          onClick={(e) => openLink(l.url, card, e.currentTarget)}
        >
          <IconExternal size={12} />
          <span>{l.label}</span>
        </button>
      ))}
    </div>
  );
}

/** What to do, top to bottom. What a step opens and pastes sits right under it. */
function Steps({ c, steps, open }: { c: Item; steps: ActionStep[]; open: boolean }) {
  return (
    <section class="a-sect">
      <h2 class="h2">
        Your steps <span>{steps.filter((s) => s.done).length} of {steps.length} done</span>
      </h2>
      <ol class="steps">
        {steps.map((s, index) => (
          <li key={index} class={s.done ? "ticked" : undefined}>
            <label class="step">
              <input
                type="checkbox"
                checked={s.done}
                disabled={!open}
                onChange={(event) => {
                  // Keep the saved value until the server accepts this revision.
                  event.currentTarget.checked = s.done;
                  void update(c, "toggle_step", { index });
                }}
              />
              <span class="step-n">{index + 1}.</span>
              <span class="step-t">
                <LinkedText text={s.text} />
              </span>
            </label>
            {!!s.links?.length && <LinkButtons links={s.links} />}
            {!!s.copy?.length && (
              <div class="step-copy">
                {s.copy.map((b, i) => (
                  <div class="step-copy-row" key={i + "-" + b.text}>
                    <div>
                      <b>{b.label}</b>
                      {b.hint && <span>{b.hint}</span>}
                    </div>
                    <div class={"copy-b" + (b.mono ? " mono" : "")}>{b.text}</div>
                    <CopyButton b={b} />
                  </div>
                ))}
              </div>
            )}
          </li>
        ))}
      </ol>
    </section>
  );
}

function Comparison({ c, preview, onPreview }: {
  c: Item; preview?: string; onPreview?: (letter: string | undefined) => void;
}) {
  const q = c.question;
  const rows = c.pr?.comparison_rows ?? c.action?.changes;
  const example = c.pr?.worked_example ?? c.action?.worked_example;
  const columns = [{ key: "before", title: "Before" }, { key: "after", title: "After" }];
  const subject = q?.subject || c.pr?.subject || "What changes";
  const boxRef = useRef<HTMLDivElement>(null);
  const [narrow, setNarrow] = useState(false);
  const exampleId = useId();
  const picked = q ? (q.answer?.picked ?? (q.status === "open" ? draftFor(q, drafts.value).pick : [])) : [];
  const show = !!(rows?.length || q?.changes?.length || example || q?.worked_example);
  useLayoutEffect(() => {
    const el = boxRef.current;
    if (!el) return;
    const size = () => setNarrow(el.clientWidth > 0 && el.clientWidth < 460);
    const ro = new ResizeObserver(size);
    ro.observe(el);
    size();
    return () => ro.disconnect();
  }, [show]);
  if (!show) return null;
  const shown = q ? shownQuestionOption(q, picked, preview) : "a";
  const showSwitcher = !!q && q.options.length > 1 && (narrow || q.options.length > 4);
  return (
    <section class="a-sect">
      <h2 class="h2">{subject}</h2>
      <div class="mk-card comparison" ref={boxRef}>
        {showSwitcher && (
          <div class="mx-switch" role="group" aria-label="Compare option">
            {q.options.map((o) => (
              <button
                key={o.letter}
                type="button"
                class={"btn sm" + (shown === o.letter ? " on" : "")}
                aria-pressed={shown === o.letter}
                onClick={() => onPreview?.(o.letter)}
              >
                Show {o.letter}
              </button>
            ))}
          </div>
        )}
        {q
          ? <QuestionMatrix q={q} narrow={narrow} picked={picked} shown={shown} />
          : (
            <MatrixTable columns={columns} small={narrow} subject={subject}>
              {rows?.map((r, i) => (
                <MatrixRow key={i} columns={columns} label={r.what} values={[r.before, r.after]} />
              ))}
              {example && (
                <>
                  <MatrixBand id={exampleId} count={columns.length} label={`Example · ${example.case}`} />
                  <MatrixRow label="In that case" columns={columns} bandId={exampleId} values={[example.before, example.after]} />
                </>
              )}
            </MatrixTable>
          )}
      </div>
    </section>
  );
}
type ImageResult = ImageState & { too_tall?: unknown };
function Media({ c }: { c: Item }) {
  const [zoom, setZoom] = useState<number | null>(null);
  const [otherImages, setImages] = useState<ImageResult[]>([]);
  const [clips, setClips] = useState<string[]>([]);
  const [failed, setFailed] = useState<Set<number>>(new Set());
  const photos = c.data.pictures ?? [], videos = c.data.videos ?? [];
  const id = c.data.id, post = c.pr?.post;
  const questionImages = useQuestionPictures(c.question?.id, 0, photos.length);
  const images: ImageResult[] = c.question ? questionImages : otherImages;
  useEffect(() => {
    if (c.kind === "question") return;
    let live = true;
    photos.forEach((_, index) => {
      rpc.call<ImageResult>(c.kind + ".picture", { id, post, index }).catch(() => ({
        message: "Picture unavailable",
      })).then((result) => {
        if (!live) return;
        setImages((prev) => {
          const a = prev.slice();
          a[index] = result;
          return a;
        });
      });
    });
    videos.forEach((_, index) => {
      rpc.call<{ url: string }>("card.video", { id, kind: c.kind, post, index }).then(({ url }) => {
        if (live) {
          setClips((prev) => {
            const a = prev.slice();
            a[index] = url;
            return a;
          });
        }
      }).catch(() => {
        if (live) toast("error", "Couldn’t load this clip.");
      });
    });
    return () => {
      live = false;
    };
  }, [id, post, c.kind]);
  if (!photos.length && !videos.length) return null;
  const pictures = photos.map((p, i) => ({ ...p, ...images[i] }));
  return (
    <section class="a-sect">
      <h2 class="h2">
        See it{" "}
        <span>
          {[
            photos.length ? photos.length + (photos.length === 1 ? " picture" : " pictures") : "",
            videos.length ? videos.length + (videos.length === 1 ? " clip" : " clips") : "",
          ].filter(Boolean).join(" and ")}
        </span>
      </h2>
      <div class="a-pair">
        {pictures.map((p, i) => (
          <figure key={i} class="media">
            {p.src
              ? (
                <button
                  type="button"
                  class="photo"
                  aria-label={"Zoom " + p.caption}
                  onClick={() => setZoom(i)}
                >
                  <img src={p.src} alt={p.caption} onError={p.onError} />
                  {p.side && <b class={p.side}>{p.side === "before" ? "Before" : "After"}</b>}
                  <b class="zoom">Zoom</b>
                </button>
              )
              : (
                <div class="missing">
                  {p.too_tall ? "Too tall to preview" : p.message ?? "Loading…"}
                  {p.retry && <button type="button" class="qv-btn" onClick={p.retry}>Retry</button>}
                </div>
              )}
            <figcaption>{p.caption}</figcaption>
          </figure>
        ))}
        {videos.map((v, i) => c.question
          ? <QuestionClip key={"v" + i} id={id} index={i} clip={v} />
          : (
            <figure key={"v" + i} class="media">
              {clips[i] && (
                <video
                  controls
                  playsInline
                  preload="metadata"
                  src={clips[i]}
                  aria-label={v.caption}
                  onError={() => setFailed((old) => new Set(old).add(i))}
                />
              )}
              {failed.has(i) && (
                <div role="status">
                  This player couldn’t load the clip. Reopen the card or check your video codecs.
                </div>
              )}
              <figcaption>{v.caption}{v.duration_s != null && " · " + v.duration_s + " s"}</figcaption>
            </figure>
          ))}
      </div>
      {zoom != null && pictures[zoom] && (
        <PictureViewer
          pictures={pictures}
          index={zoom}
          onClose={() => setZoom(null)}
          onStep={(n) => setZoom((zoom + n + pictures.length) % pictures.length)}
        />
      )}
    </section>
  );
}
function CardBody({ c }: { c: Item }) {
  const { tab, question: q, pr: p, action: a, data: d } = c;
  const [preview, setPreview] = useState<string>();
  const pickedKey = q ? (q.answer?.picked ?? (q.status === "open" ? draftFor(q, drafts.value).pick : [])).join(",") : "";
  useEffect(() => setPreview(undefined), [q?.id, q?.status, pickedKey]);
  const now = clock.value, read = p?.github?.at;
  const age = now - (read ?? d.updated_at);
  const context = { tab, card: c.number };
  const open = p ? stillWaits(p) : d.status === "open";
  const delivery = q?.answer?.delivery;
  const failed = notDelivered(delivery);
  const action = a?.primary_action;
  const resumable = () => open && a?.resume_schedule_id != null
    ? schedules.value.find((s) => s.id === a.resume_schedule_id && canResumeFromCard(s, Date.now()))
    : undefined;
  const resume = resumable();
  // Refresh at the boundary even if no schedule event arrives between card clock ticks.
  const until = Math.min(resume?.ends_at ?? Infinity, resume?.expires_at ?? Infinity);
  useEffect(() => {
    const delay = until - Date.now();
    if (delay > 2_147_483_647) return;
    const timer = setTimeout(() => clock.value = Date.now(), Math.max(0, delay));
    return () => clearTimeout(timer);
  }, [until, now]);
  const label = completionLabel(action?.label, !!resume);
  const actionLink = action?.url && (
    <button
      type="button"
      class="btn"
      onClick={(e) => openLink(action.url!, context, e.currentTarget)}
    >
      Open {URL.canParse(action.url) ? new URL(action.url).hostname : "link"}
    </button>
  );
  const details = [
    ["Who notices", p?.who_notices],
    ["Tests", p?.tests],
    ["Undo", p?.undo],
    ["After merge", p?.after_merge],
    ["Commit", p?.head_sha],
    ["Background", q?.background],
    ["If you don't answer", q?.if_no_answer],
    ["Holding up", q?.holding_up],
    ["Technical notes", q?.technical ?? p?.technical],
    ["Notes", d.details],
  ];
  const links = q?.links ?? a?.links ??
    (p?.github?.url ? [{ label: "Open on GitHub", url: p.github.url }] : []);
  useEffect(() => () => closePeek(tab, false), [tab]);
  useEffect(() => {
    if (!p || !open) return;
    // A restored tab or a tab selected from the strip can also have an old reading.
    if (!p.github || Date.now() - p.github.at > REFRESH_EVERY_MS) {
      refreshPrs(p.id, false).catch(() => {});
    }
    const id = setInterval(() => refreshPrs(p.id, false).catch(() => {}), REFRESH_EVERY_MS);
    return () => clearInterval(id);
  }, [p?.id, open]);
  return (
    <CardCtx.Provider value={context}>
      <div class="pbar">
        <b>
          <IconPanel size={12} />Card
        </b>
        <span>from Needs you · posted by {c.who}</span>
        <span class="sp" />
        <span class="ok">
          <i />
          {p?.read_error
            ? "GitHub read failed"
            : (read ? "read from GitHub " : "updated ") + (age < 60000 ? "just now" : span(age) + " ago")}
        </span>
      </div>
      <div class="pscroll">
        <div class="a-page">
          <div class="a-chips">
            <span class="chip proj" style={{ "--pc": projectColor(c.project) }}>
              <i />
              {c.project}
            </span>
            <span class="chip">
              <SymbolIcon name={c.kind} />
              {c.type}
              {" · " + c.number}
              {d.est_minutes != null && " · about " + d.est_minutes + " min"}
            </span>
            {open && a?.blocking_prod && <span class="chip bad">Blocking production</span>}
            <CardReminder c={c} />
            {d.due_at != null && (
              <span class="chip warn" title={new Date(d.due_at).toLocaleString()}>
                {deadline(d.due_at, now)}
                {d.due_label && " · " + d.due_label}
              </span>
            )}
          </div>
          <h1 class="mk-title">{c.title}</h1>
          <p class="mk-take">
            <LinkedText text={c.summary} />
          </p>
          <RewriteLine card={d} />
          {p &&
            resultIssues(p).map((n, i) => (
              <p class="qv-warn" key={i}>
                The result hasn’t reached {n.delivery.to ?? p.poster.label}. {n.delivery.note}
              </p>
            ))}
          {q?.example && (
            <p>
              <LinkedText text={q.example} />
            </p>
          )}
          <Comparison c={c} preview={preview} onPreview={setPreview} />
          <Media key={q?.id ?? a?.media_version ?? p?.post ?? 0} c={c} />
          {q && <Candidates q={q} />}
          {!!a?.steps?.length && <Steps c={c} steps={a.steps} open={open} />}
          {!!d.copy_blocks?.length && (
            <section class="a-sect">
              <h2 class="h2">Ready to copy</h2>
              {d.copy_blocks.map((b, i) => <CopyBlock key={i + "-" + b.text} b={b} />)}
            </section>
          )}
          {!!links.length && (
            <section class="a-sect" aria-label="Links">
              <LinkButtons links={links} />
            </section>
          )}
          <details class="a-sect">
            <summary>Details</summary>
            <p>{c.number} · {c.who} · {new Date(d.created_at).toLocaleString()}</p>
            <RewriteDetails card={d} />
            {p && (
              <button
                type="button"
                class="qv-link"
                onClick={() => checkPrAgain(p).catch((e) => toast("error", String(e)))}
              >
                Check GitHub again
              </button>
            )}
            {p && githubTitle(p) && (
              <p>
                <strong>GitHub title</strong>
                <br />
                {githubTitle(p)}
              </p>
            )}
            {p?.costs && Object.entries(p.costs).map(([label, value]) => (
              <p key={label}>
                <strong>{label}</strong> {value}
              </p>
            ))}
            {details.map(([label, value]) =>
              value && (
                <p key={label}>
                  <strong>{label}</strong>
                  <br />
                  <LinkedText text={value} />
                </p>
              )
            )}
          </details>
          {q?.answer && <Answered q={q} now={now} docked />}
        </div>
      </div>
      <footer class="a-dock">
        {!open && q?.answer
          ? (
            <div class="bt">
              <span class={failed ? "qv-warn" : undefined} role="status">
                {failed
                  ? "Answered · not delivered"
                  : delivery?.dismissed_at != null
                  ? "Answered · dismissed"
                  : "Answered"}
              </span>
              <span class="sp" />
              <AnswerActions q={q} />
            </div>
          )
          : !open
          ? (
            <span>
              {p?.status === "merged" && p.merge?.armed_at != null
                ? "Merged after its checks passed"
                : d.status.replaceAll("_", " ")} {d.rejected?.reason}
            </span>
          )
          : p
          ? (
            <Dock
              p={p}
              key={p.post}
              now={now}
              order={String(p.post)}
              onPick={(next) => {
                const n = Array.from(allItems.peek().values()).find((i) => i.pr?.id === next.id);
                if (n) startCard(n);
              }}
              compact={<QuickActions c={c} dock />}
            />
          )
          : (
            <>
              {q?.status === "open" && (
                <div class="answer">
                  <Answering
                    q={q}
                    now={now}
                    compact
                    onPick={(letter, selected) => {
                      if (selected && preview && preview !== letter) {
                        setPreview(undefined);
                        return true;
                      }
                      return false;
                    }}
                  />
                </div>
              )}
              {resume && (
                <div class="a-resume">
                  <span>
                    <IconClock size={14} />
                    <span>
                      Paused schedule · <strong>{resume.name}</strong>
                    </span>
                  </span>
                  {actionLink}
                </div>
              )}
              <div class="bt">
                {a && (
                  <button
                    type="button"
                    class="btn primary"
                    aria-label={label}
                    data-tip={resume ? `Resume “${resume.name}” when marking this card done` : undefined}
                    onClick={() => void update(c, "complete", resume && resumable() ? { resume_schedule: true } : {})}
                  >
                    <IconCheck size={14} />
                    <span>{label}</span>
                  </button>
                )}
                {resume
                  ? (
                    <button
                      type="button"
                      class="btn ghost"
                      aria-label="Mark done only"
                      data-tip={`Leave “${resume.name}” paused`}
                      onClick={() => void update(c, "complete", { resume_schedule: false })}
                    >
                      Mark done only
                    </button>
                  )
                  : actionLink}
                <span class="sp" />
                <QuickActions c={c} dock />
              </div>
            </>
          )}
      </footer>
      <CardPeek tab={tab} />
    </CardCtx.Provider>
  );
}
export function CardPanelView({ tab }: { tab: number }) {
  const c = allItems.value.get(tab);
  const [missing, set] = useState(false);
  const waiting = withCardWriter(tab)
    ? "Card-writer is rewording this card. The new version opens here when it’s ready."
    : missing
    ? "This card is unavailable."
    : "Loading card…";
  useEffect(() => {
    if (!c) {
      const info = parseCardTab(tab)!;
      fetchItem(info.kind, info.id).catch(() => set(true));
    }
  }, [tab, !!c]);
  return (
    <div class={"card-panel-view" + (c?.pr ? " prs-view" : "")} tabIndex={-1} data-card-tab={tab}>
      {c ? <CardBody c={c} /> : <p>{waiting}</p>}
    </div>
  );
}
