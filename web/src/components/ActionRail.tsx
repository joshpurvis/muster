import { createPortal } from "preact/compat";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { channelLayout, fullscreen, hereIds, layout, toast } from "../state.ts";
import { railSettings } from "../layout/channels.ts";
import { allPanes } from "../layout/tree.ts";
import { moveRail, setRail, startCard, toggleRail } from "../actions.ts";
import { IconClock, IconPanel, IconX, IconZap } from "../icons.tsx";
import { BlockedButton } from "./BlockedLog.tsx";
import {
  actionItems,
  changeItem,
  clock,
  merging,
  openItems,
  railProject,
  railSort,
  railType,
  sleeping,
  snoozed,
} from "../cards.ts";
import {
  deadline,
  duration,
  hour,
  type Item,
  morning,
  projectColor,
  reminderLabel,
  sections,
  type Sort,
  span,
  time,
  waitingSince,
} from "../cards_model.ts";
import { notDelivered } from "../questions.ts";
import { cancelMergeWhenReady, checksText, target } from "../prs.ts";
import { AnswerActions } from "./QuestionsView.tsx";
import { queuedMerges } from "../prs_merges.ts";
import type { Pr } from "../types.ts";
import { rejectDraft, setRejectDraft } from "../card_drafts.ts";

export function SymbolIcon({ name }: { name: string }) {
  const path: Record<string, string> = {
    Snooze: "M20 14.5A8.5 8.5 0 1 1 9.5 4a7 7 0 0 0 10.5 10.5Z",
    Discuss: "M20 12a8 8 0 0 1-11.8 7L4 20l1-4.2A8 8 0 1 1 20 12Z",
    Move: "M4 8h15l-4-4M20 16H5l4 4",
    question: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0 M9.5 9.5a2.6 2.6 0 1 1 4 2.2q-1.5 1-1.5 2.2 M12 17v.1",
    pr:
      "M6 8v8M18 16v-6q0-4-4-4h-2m3-3-3 3 3 3M8 6a2 2 0 1 1-4 0 2 2 0 0 1 4 0M8 18a2 2 0 1 1-4 0 2 2 0 0 1 4 0M20 18a2 2 0 1 1-4 0 2 2 0 0 1 4 0",
  };
  if (name === "Reject") return <IconX size={13} />;
  if (name === "card") return <IconZap size={12} />;
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.7"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d={path[name]} />
    </svg>
  );
}
/** True once the change is made; a failure is said in a toast. */
export async function update(c: Item, action: string, args?: Record<string, unknown>): Promise<boolean> {
  try {
    const resumed = await changeItem(c, action, args);
    if (action === "complete" && args?.resume_schedule != null) {
      toast(
        "success",
        resumed ? `Marked done and resumed “${resumed}”.` : "Marked done. Schedule unchanged.",
      );
    }
    return true;
  } catch (e) {
    toast("error", e instanceof Error ? e.message : String(e));
    return false;
  }
}
function CardPopover(
  { c, button, reject, updated_at, close }: {
    c: Item;
    button: HTMLElement;
    reject: boolean;
    updated_at: number;
    close: () => void;
  },
) {
  const ref = useRef<HTMLDivElement>(null);
  const [value, show] = useState(reject ? rejectDraft(c.tab) : "");
  // A reason outlives the popover, which any click outside closes (dragging the card's tab, say),
  // until it is sent or dropped with Cancel or Esc.
  const setValue = (next: string) => {
    show(next);
    if (reject) setRejectDraft(c.tab, next);
  };
  const cancel = () => {
    if (reject) setRejectDraft(c.tab, "");
    close();
  };
  const now = Date.now();
  useLayoutEffect(() => {
    const el = ref.current!;
    const anchor = button.getBoundingClientRect();
    el.style.left = Math.max(
      6,
      Math.min(innerWidth - el.offsetWidth - 8, anchor.left + anchor.width / 2 - el.offsetWidth / 2),
    ) + "px";
    el.style.top = Math.max(
      4,
      anchor.bottom + el.offsetHeight + 12 > innerHeight
        ? anchor.top - el.offsetHeight - 5
        : anchor.bottom + 5,
    ) + "px";
    const outside = (e: Event) => {
      if (!el.contains(e.target as Node)) {
        close();
      }
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        cancel();
        button.focus();
      }
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", escape, true);
    document.addEventListener("scroll", outside, true);
    el.querySelector<HTMLElement>("input,textarea")?.focus({ preventScroll: true });
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("keydown", escape, true);
      document.removeEventListener("scroll", outside, true);
    };
  }, [button]);
  const choose = (until: number) => {
    close();
    void update(c, "snooze", { snoozed_until: until });
  };
  const presets: [string, number][] = [["In 1 hour", now + hour], ["In 3 hours", now + 3 * hour], [
    "Tomorrow morning",
    morning(now),
  ], ["Next week", morning(now, true)]];
  return createPortal(
    <div class="card-pop" ref={ref} role="dialog" aria-label={reject ? "Reject this card" : "Snooze until"}>
      {reject
        ? (
          <>
            <h5>Reject this card</h5>
            <div class="quick">
              {["Not needed", "Wrong approach", "Already done"].map((r) => (
                <button
                  type="button"
                  key={r}
                  onClick={() => setValue(r)}
                >
                  {r}
                </button>
              ))}
            </div>
            <div style={{ padding: "0 6px" }}>
              <textarea
                aria-label="Reason"
                maxLength={500}
                placeholder="Add a short reason (optional)"
                value={value}
                onInput={(e) => setValue(e.currentTarget.value)}
              />
            </div>
            <div class="row">
              <button type="button" class="pb1" onClick={cancel}>Cancel</button>
              <button
                type="button"
                class="pb1 danger"
                onClick={() => {
                  close();
                  void update(c, "reject", { reason: value.trim() || undefined, updated_at })
                    .then((sent) => sent && setRejectDraft(c.tab, ""));
                }}
              >
                Reject
              </button>
            </div>
          </>
        )
        : (
          <>
            <h5>Snooze until</h5>
            {presets.map(([label, at], i) => (
              <button
                type="button"
                class="o"
                key={label}
                onClick={() => choose(at)}
              >
                {label}
                <span>
                  {i >= 2 ? new Date(at).toLocaleDateString("en-GB", { weekday: "short" }) + " " : ""}
                  {time(at)}
                </span>
              </button>
            ))}
            <hr />
            <form
              class="custom"
              onSubmit={(e) => {
                e.preventDefault();
                if (duration(value)) choose(Date.now() + duration(value));
              }}
            >
              <input
                aria-label="Custom duration"
                placeholder="30m, 2 hours, 1w"
                value={value}
                onInput={(e) => setValue(e.currentTarget.value)}
              />
              <button type="submit" class="pb1" disabled={!duration(value)}>Snooze</button>
            </form>
          </>
        )}
    </div>,
    document.body,
  );
}
export function CardReminder({ c }: { c: Item }) {
  const label = reminderLabel(c.action, clock.value);
  if (!label) return null;
  return <span class="chip info card-alert" title="Reminders pause during quiet hours.">{label}</span>;
}

export function QuickActions({ c, dock = false }: { c: Item; dock?: boolean }) {
  const [popover, set] = useState<{ button: HTMLElement; reject: boolean; updated_at: number } | null>(null);
  if (!c.pr && c.data.status !== "open" || c.pr && !["waiting", "stale", "merging"].includes(c.pr.status)) {
    return null;
  }
  if (c.pr && (queuedMerges.value.has(c.data.id) || c.pr.status === "merging")) return null;
  if (snoozed(c)) {
    return <button type="button" class="a-start" onClick={() => void update(c, "unsnooze")}>Wake now</button>;
  }
  return (
    <>
      {(dock ? ["Discuss", "Snooze", "Reject"] : ["Snooze", "Discuss", "Reject"]).map((name) => (
        <button
          type="button"
          key={name}
          class={dock ? "btn ghost sm" + (name === "Reject" ? " bad" : "") : "a-ic"}
          aria-label={name}
          data-tip={name === "Discuss" ? "Discuss in a fresh chat" : name}
          aria-haspopup={name === "Discuss" ? undefined : "dialog"}
          aria-expanded={name === "Discuss" ? undefined : !!popover && popover.reject === (name === "Reject")}
          onClick={(e) =>
            name === "Discuss"
              ? startCard(c, true)
              : set({ button: e.currentTarget, reject: name === "Reject", updated_at: c.data.updated_at })}
        >
          <SymbolIcon name={name} />
          {dock && <span>{name}</span>}
        </button>
      ))}
      {popover && (
        <CardPopover
          c={c}
          {...popover}
          close={() => set(null)}
        />
      )}
    </>
  );
}
function Row({ c, first }: { c: Item; first: boolean }) {
  const open = hereIds.value.has(c.tab), due = c.data.due_at, now = clock.value;
  const wait = snoozed(c);
  const q = c.question;
  const failed = q?.status === "answered" && notDelivered(q.answer?.delivery);
  const blocking = c.action?.blocking_prod === true;
  // Open in a tab somewhere is quieter than the card a group is showing right now.
  const shown = open && !!layout.value && allPanes(layout.value.root).some((p) => p.active === c.tab);
  return (
    <article
      class={"a-card" + (blocking ? " blocking" : "") + (open ? " open" : "") + (shown ? " shown" : "") + (first ? " first" : "")}
      aria-current={shown ? "true" : undefined}
      data-kind={c.kind}
      style={{ "--pc": projectColor(c.project) }}
    >
      <div class="m">
        <span class="pb">
          <i />
          {c.project}
        </span>
        {blocking && <span class="card-prod">Blocking prod</span>}
        <CardReminder c={c} />
        <span class="ty">
          <SymbolIcon name={c.kind} />
          {c.type}
          <span class="a-num">{c.number}</span>
        </span>
      </div>
      <h4>{c.title}</h4>
      <p>{c.summary}</p>
      <div class="f">
        {failed
          ? <span class="a-due warm" title="Answer not delivered">Not delivered</span>
          : wait
          ? <span class="a-due">Wakes in {span(c.data.snoozed_until! - now)}</span>
          : due != null
          ? (
            <span
              class={"a-due" + (due - now <= 4 * hour ? " hot" : due - now <= 24 * hour ? " warm" : "")}
              title={new Date(due).toLocaleString() + " " + (c.data.due_label ?? "")}
            >
              <IconClock size={12} />
              {deadline(due, now)}
              {due > now && due - now < 24 * hour && <b>· {time(due)}</b>}
            </span>
          )
          : <span class="a-due">Waiting {span(now - waitingSince(c))}</span>}
        {failed ? <AnswerActions q={q} rail /> : <QuickActions c={c} />}
        <button type="button" class="a-start" onClick={() => startCard(c)}>
          {open || failed ? "Open" : "Start"}
        </button>
      </div>
    </article>
  );
}
/** A pull request Muster merges when its checks complete: how far they are, Cancel and Open. */
function MergingRow({ c, p }: { c: Item; p: Pr }) {
  const shown = hereIds.value.has(c.tab) && !!layout.value && allPanes(layout.value.root).some((x) => x.active === c.tab);
  return (
    <article class={"a-card merging" + (shown ? " shown" : "")} aria-current={shown ? "true" : undefined} data-kind="pr"
      style={{ "--pc": projectColor(c.project) }}>
      <div class="m">
        <span class="pb">
          <i />
          {c.project}
        </span>
        <span class="ty">
          <span class="a-num">{c.number}</span>
        </span>
      </div>
      <h4>{c.title}</h4>
      <p title={p.read_error?.text}>{checksText(p)}</p>
      <div class="f">
        <button type="button" class="a-start a-cancel" aria-label={`Cancel auto-merge of ${target(p)}`}
          onClick={() => cancelMergeWhenReady(p).catch((e) => toast("error", e instanceof Error ? e.message : String(e)))}>
          Cancel
        </button>
        <button type="button" class="a-start" onClick={() => startCard(c)}>Open</button>
      </div>
    </article>
  );
}
export function ActionRail() {
  const rail = railSettings(channelLayout.value?.rail);
  const drag = useRef<{ x: number; width: number } | null>(null);
  if (rail.hidden || fullscreen.value !== null) return null;
  const left = rail.side === "left";
  const move = "Move Needs you to the " + (left ? "right" : "left");
  const all = openItems.value, projects = Array.from(new Set(all.map((c) => c.project))).sort();
  const project = projects.includes(railProject.value) ? railProject.value : "";
  const filtered = all.filter((c) => !project || c.project === project);
  const rows = filtered.filter((c) => snoozed(c) === sleeping.value && !merging(c));
  const later = sleeping.value || railType.value !== "all" && railType.value !== "pr" ? [] : filtered.filter(merging);
  const groups = sections(
    rows.filter((c) => railType.value === "all" || railType.value === c.kind),
    railSort.value,
  );
  const first = groups.find(([, list]) => list.length)?.[1][0];
  const dir = left ? 1 : -1;
  return (
    <aside class={"action-rail " + rail.side} style={{ width: rail.width }} aria-label="Needs you">
      <div
        class="rail-edge"
        role="separator"
        aria-label="Resize Needs you"
        aria-orientation="vertical"
        aria-valuemin={260}
        aria-valuemax={440}
        aria-valuenow={rail.width}
        tabIndex={0}
        onPointerDown={(e) => {
          drag.current = { x: e.clientX, width: rail.width };
          e.currentTarget.setPointerCapture(e.pointerId);
          e.preventDefault();
        }}
        onPointerMove={(e) => {
          if (drag.current) setRail({ width: drag.current.width + dir * (e.clientX - drag.current.x) });
        }}
        onLostPointerCapture={() => drag.current = null}
        onDblClick={() => setRail({ width: 310 })}
        onKeyDown={(e) => {
          if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
            e.preventDefault();
            setRail({ width: rail.width + dir * (e.key === "ArrowLeft" ? -10 : 10) });
          }
        }}
      />
      <header class="a-head">
        <div class="r1">
          <h3>
            Needs you <em>{actionItems.value.length}</em>
          </h3>
          <BlockedButton />
          <button type="button" class="rh-btn" aria-label={move} data-tip={move} onClick={moveRail}>
            <SymbolIcon name="Move" />
          </button>
          <button
            type="button"
            class="rh-btn"
            aria-label="Hide Needs you"
            data-tip="Hide Needs you"
            data-keys="Alt+I"
            onClick={toggleRail}
          >
            <IconPanel size={14} />
          </button>
        </div>
        <div class="a-types">
          {([["all", "All"], ["pr", "PRs"], ["question", "Questions"], ["card", "Actions"]] as const).map((
            [k, name],
          ) => (
            <button
              type="button"
              key={k}
              class={railType.value === k ? "on" : ""}
              aria-pressed={railType.value === k}
              onClick={() => railType.value = k}
            >
              {name} <span>{rows.filter((c) => k === "all" || c.kind === k).length}</span>
            </button>
          ))}
        </div>
        <div class="a-view">
          <select
            aria-label="Project"
            value={project}
            onChange={(e) => railProject.value = e.currentTarget.value}
          >
            <option value="">All projects</option>
            {projects.map((p) => <option key={p}>{p}</option>)}
          </select>
          <select
            aria-label="Sort cards"
            value={railSort.value}
            onChange={(e) => railSort.value = e.currentTarget.value as Sort}
          >
            <option value="deadline">Deadline first</option>
            <option value="oldest">Oldest first</option>
            <option value="newest">Newest first</option>
            <option value="project">By project</option>
          </select>
          <button
            type="button"
            class="snz"
            aria-pressed={sleeping.value}
            onClick={() => sleeping.value = !sleeping.value}
          >
            <SymbolIcon name="Snooze" />
            {filtered.filter((c) => snoozed(c)).length} snoozed
          </button>
        </div>
      </header>
      <div class="rail-scroll" key={[railType.value, project, railSort.value, sleeping.value].join("-")}>
        {groups.map(([name, list], i) =>
          list.length > 0 && (
            <section key={i + ":" + name}>
              <div class="a-sec">
                {name}
                <span>{list.length}</span>
              </div>
              {list.map((c) => <Row key={c.tab} c={c} first={c === first} />)}
            </section>
          )
        )}
        {!first && (
          <p class="rail-empty">
            {sleeping.value
              ? "No snoozed cards"
              : all.some((c) => !merging(c))
              ? "No cards match these filters"
              : "You’re all caught up."}
          </p>
        )}
        {later.length > 0 && (
          <section class="a-merging">
            <div class="a-sec">
              Merging when checks complete
              <span>{later.length}</span>
            </div>
            {later.map((c) => <MergingRow key={c.tab} c={c} p={c.pr!} />)}
          </section>
        )}
      </div>
    </aside>
  );
}
