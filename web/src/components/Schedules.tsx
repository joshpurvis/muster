// Schedules in the sidebar (docs/UI.md "Agents in the sidebar"): each agent's schedules in its
// card with their run history, the "Needs you" box, the "All schedules paused" notice, the
// Channels header's schedule items, and the New / Edit schedule and Scheduling settings dialogs.
// Runs are ordinary agent messages, so a run's message opens in the message overlay.
import type { ComponentChildren } from "preact";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { rpc } from "../rpc.ts";
import {
  agentMessages,
  agents,
  agentsSupported,
  sessions,
  knowSchedule,
  scheduleHistoryOpen,
  loadScheduleRuns,
  scheduleRuns,
  schedules,
  scheduleSettings,
  schedulesSupported,
  prefs,
  setPref,
  toast,
} from "../state.ts";
import { expiredKey, failingLabel, type HeldQueue, heldQueues, heldText, hideRun, needsYouItems } from "../sidebar.ts";
import * as A from "../actions.ts";
import { notes } from "../notes.ts";
import { UNATTENDED_WARNING } from "../agents.ts";
import {
  type AgentChoice,
  blankWhen,
  DAY_NAMES,
  defaultScheduleAgent,
  draftOfWhen,
  expiresLabel,
  isExpired,
  isSubscriptionClaude,
  longWhen,
  missedAutoText,
  localInput,
  windowLabel,
  nextLabel,
  nextWhen,
  noteChoice,
  OUTCOME_LABEL,
  outcomeTone,
  capSummary,
  parseCap,
  parseTime,
  PRESETS,
  runKindLabel,
  runLine,
  runReason,
  scheduleAgents,
  type ScheduleFields,
  schedulePatch,
  type WhenDraft,
  whenOfDraft,
  whenToSend,
  segStep,
  blankThen,
  blankTrigger,
  draftOfThen,
  draftOfTrigger,
  isTrigger,
  slug,
  type ThenDraft,
  thenOfDraft,
  TRIGGER_KINDS,
  type TriggerDraft,
  type TriggerKind,
  watchLabel,
  whenOfTrigger,
  withSteps,
  nestedSteps,
  noteOptions,
  isProposal,
  isHeld,
  heldHeadline,
  replacesLine,
  madeByLabel,
  proposalFacts,
  promptIsLong,
  readingWithZone,
  FILES_DEPTH,
  thenSteps,
} from "../schedules.ts";
import type { Schedule, SchedulePreview, ScheduleRun, ScheduleSettings, WhenInput } from "../types.ts";
import { KIND_LABEL } from "../types.ts";
import { Kbd, Spinner } from "./common.tsx";
import { openMenu, type MenuItem } from "./Menu.tsx";
import { IconAgents, IconChevron, IconChevronDown, IconClock, IconMail, IconMore, IconPause, IconShieldAlert, IconSpark, IconZap } from "../icons.tsx";
import { MoreOptions, PillSelect } from "./DialogKit.tsx";
import { cx } from "../util.ts";
import { idleText } from "../cache.ts";

/** "$1.23". */
export function money(v: number): string {
  return `$${v.toFixed(2)}`;
}

type ModalT = (
  p: { children: ComponentChildren; class?: string; label: string; onClose?: () => void },
) => ComponentChildren;

// ---------------- in the sidebar ----------------

/** The Channels header's schedule items: new schedule, pause all, scheduling settings. */
export function scheduleHeaderItems(): MenuItem[] {
  if (!schedulesSupported.value) return [];
  const paused = !!scheduleSettings.value?.paused;
  return [
    { label: "New schedule…", run: () => A.newScheduleDialog() },
    "sep",
    { label: "Pause all schedules", checked: paused, run: () => A.setAllSchedulesPaused(!paused) },
    { label: "Scheduling settings…", run: () => A.scheduleSettingsDialog() },
  ];
}

/** "All schedules paused · Resume", under the Channels header while Pause all is on. */
export function SchedulesPausedNotice() {
  if (!schedulesSupported.value || !scheduleSettings.value?.paused) return null;
  return (
    <div class="sch-paused-note" role="status">
      <IconPause size={12} />
      <span>All schedules paused</span>
      <button type="button" class="sch-link" onClick={() => A.setAllSchedulesPaused(false)}>Resume</button>
    </div>
  );
}

/** "Needs you", at the top of the sidebar while anything waits for the human: sessions whose
 * queued messages are held (its name shows its tab), then schedules waiting for approval
 * (Approve / Edit… / Dismiss), then schedules whose last run failed (its history on click, the
 * schedule's menu, Hide). Gone when empty. `openAgent` opens the agent's card. */
/** Which Needs you item had keyboard focus, so when it goes (approved, dismissed or hidden, by
 * its button, its menu or from another window, however long the reply takes) focus moves to the
 * item now at its place, else the agent's row, else the Channels heading, never to the page. */
const nyFocus = { index: -1, agent: 0, schedule: 0 };

export function NeedsYou({ now, openAgent }: { now: number; openAgent: (agent: number) => void }) {
  const items = schedulesSupported.value ? needsYouItems(schedules.value, prefs.value.hiddenRuns) : [];
  const held = heldQueues(sessions.value.values(), agentsSupported.value ? agents.value : []);
  const count = items.length + held.length;
  useLayoutEffect(() => {
    const at = document.activeElement;
    if (nyFocus.index < 0 || (at && at !== document.body && at.isConnected)) return;
    // Its item is still there (focus left by a click on empty space): nothing went, nothing to do.
    if (document.querySelector(`.needs-you .ny-item[data-schedule="${nyFocus.schedule}"]`)) return;
    const names = [...document.querySelectorAll<HTMLElement>(".needs-you .ny-name")];
    const to = names[Math.min(nyFocus.index, names.length - 1)] ??
      document.querySelector<HTMLElement>(`.channel-row[data-agent-id="${nyFocus.agent}"] .channel-select`) ??
      document.querySelector<HTMLElement>(".channels-panel .sidebar-heading");
    nyFocus.index = -1;
    to?.focus();
  });
  if (!count) return null;
  const track = (e: FocusEvent) => {
    const item = (e.target as HTMLElement).closest<HTMLElement>(".ny-item");
    const all = [...(e.currentTarget as HTMLElement).querySelectorAll(".ny-item")];
    nyFocus.index = item ? all.indexOf(item) : -1;
    nyFocus.agent = items.find((i) => String(i.schedule.id) === item?.dataset.schedule)?.schedule.agent_id ?? 0;
    nyFocus.schedule = Number(item?.dataset.schedule ?? 0);
  };
  const left = (e: FocusEvent) => {
    // Gone to another place on purpose (not a menu or dialog it opened, not removed from the page).
    const to = e.relatedTarget as HTMLElement | null;
    if (to && !(e.currentTarget as HTMLElement).contains(to) && !to.closest(".menu-layer, .modal-backdrop")) nyFocus.index = -1;
  };
  return (
    <section class="needs-you" aria-label={`Needs you: ${count}`} onFocusIn={track} onFocusOut={left}>
      <div class="ny-head" aria-hidden="true">
        <IconSpark size={12} /><span>Needs you</span><span class="ap-count">{count}</span>
      </div>
      <div role="list">
        {held.map((h) => <NeedsHeld key={`h${h.session.id}`} h={h} now={now} />)}
        {items.map((i) =>
          i.kind === "proposal"
            ? <NeedsProposal key={`p${i.schedule.id}`} s={i.schedule} now={now} openAgent={openAgent} />
            : i.kind === "expired"
            ? <NeedsExpired key={`x${i.schedule.id}`} s={i.schedule} openAgent={openAgent} />
            : <NeedsRun key={`r${i.schedule.id}`} s={i.schedule} now={now} />
        )}
      </div>
    </section>
  );
}

/** A session whose queued messages are held, in Needs you: its agent's name (shows its tab), how
 * many messages, how long and from whom, and why they wait. It goes by itself once the queue
 * moves; there is nothing to dismiss. */
function NeedsHeld({ h, now }: { h: HeldQueue; now: number }) {
  const { line, why } = heldText(h.held, now);
  return (
    <div role="listitem" class="ny-item ny-held" data-session={h.session.id} aria-label={`${h.who}: ${line}. ${why}.`}>
      <IconMail size={12} class="ny-icon" />
      <div class="ny-text">
        <button type="button" class="ny-name" data-tip={`Show ${h.who}'s tab`} aria-label={`Show ${h.who}'s tab: ${line}. ${why}.`}
          onClick={() => void A.gotoSession(h.session.id)}>
          {h.who}
        </button>
        <span class="ny-sub">
          <span class="ny-when" data-tip={`Waiting since ${new Date(h.held.since).toLocaleString()}`}>{line}</span>
        </span>
        <span class="ny-sub ny-why">{why}</span>
      </div>
    </div>
  );
}

/** A waiting schedule in Needs you: its name (opens its agent's card, which shows the whole
 * proposal), who proposed it and when, and Approve / Edit… / Dismiss. */
function NeedsProposal({ s, now, openAgent }: { s: Schedule; now: number; openAgent: (agent: number) => void }) {
  const m = s.made_by && s.made_by.approved_at === null ? s.made_by : null;
  const held = !m ? s.held ?? null : null;
  const fresh = !!m || (held?.what ?? ["made"]).includes("made");
  const since = m?.at ?? held?.at ?? s.updated_at;
  const by = m ? `Proposed by ${m.agent}` : heldHeadline(s);
  const on = s.agent && s.agent !== m?.agent ? ` for ${s.agent}` : "";
  const replaces = replacesLine(s, schedules.value);
  const limits = windowLabel(s, true);
  return (
    <div
      role="listitem"
      class="ny-item ny-prop"
      data-schedule={s.id}
      onKeyDown={(e) => {
        if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
          e.preventDefault();
          e.stopPropagation();
          const r = (e.target as HTMLElement).getBoundingClientRect();
          proposalMenu(s, r.left + 24, r.bottom - 4, true);
        }
      }}
      aria-label={`${s.name}. ${by}${on}, ${nextWhenPast(since, now)}.${replaces ? ` ${replaces}` : ""} Waits for your approval.${limits ? ` ${limits}` : ""}`}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        proposalMenu(s, e.clientX, e.clientY);
      }}
    >
      <IconSpark size={12} class="ny-icon" />
      <div class="ny-text">
        <button
          type="button"
          class="ny-name"
          data-tip={`Read it in ${s.agent ?? "its agent"}'s card`}
          aria-haspopup="dialog"
          onClick={() => openAgent(s.agent_id)}
        >
          {s.name}
        </button>
        <span class="ny-sub">
          {by}{on} <span class="ny-when" data-tip={new Date(since).toLocaleString()}>· {nextWhenPast(since, now)}</span>
        </span>
        {windowLabel(s) && <span class="sch-window" data-tip={windowLabel(s, true)}>{windowLabel(s)}</span>}
        {replaces && <span class="ny-sub ny-replaces">{replaces}</span>}
        <span class="ny-actions">
          <button type="button" class="btn btn-sm btn-primary sch-approve"
            onClick={() => A.approveSchedule(s)}>Approve</button>
          <button type="button" class="btn btn-sm" onClick={() => A.editSchedule(s.id)}>Edit…</button>
          {fresh
            ? <button type="button" class="btn btn-sm sch-dismiss"
              onClick={() => A.dismissProposal(s)}>Dismiss</button>
            : <button type="button" class="btn btn-sm sch-dismiss" onClick={() => A.removeSchedule(s)}>Remove…</button>}
        </span>
      </div>
    </div>
  );
}

/** An expired schedule in Needs you (a Claude subscription agent's, after 7 days): its name
 * (opens its agent's card), "expired: renew or remove", **Renew**, **Remove…** and **Hide** (until
 * it expires again); ⋯ is the schedule's menu. It goes once it is renewed or removed. */
function NeedsExpired({ s, openAgent }: { s: Schedule; openAgent: (agent: number) => void }) {
  const menuAt = (x: number, y: number, kb = false) => scheduleMenu(s, x, y, kb);
  return (
    <div
      role="listitem"
      class="ny-item ny-expired"
      data-schedule={s.id}
      aria-label={`${s.name}, on ${s.agent ?? "a removed agent"}: expired. Renew or remove it.`}
      onKeyDown={(e) => {
        if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
          e.preventDefault();
          e.stopPropagation();
          const r = (e.target as HTMLElement).getBoundingClientRect();
          menuAt(r.left + 24, r.bottom - 4, true);
        }
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        menuAt(e.clientX, e.clientY);
      }}
    >
      {s.trigger ? <IconZap size={12} class="ny-icon sch-icon-trig" /> : <IconClock size={12} class="ny-icon" />}
      <div class="ny-text">
        <span class="ny-top">
          <button type="button" class="ny-name" data-tip={`Show it in ${s.agent ?? "its agent"}'s card`}
            onClick={() => openAgent(s.agent_id)}>
            <span class="ny-label">{s.name}</span>
          </button>
          <button
            type="button"
            class="ap-icon-btn ny-more"
            aria-label={`${s.name} menu`}
            aria-haspopup="menu"
            onClick={(e) => {
              const r = e.currentTarget.getBoundingClientRect();
              menuAt(r.left, r.bottom + 4);
            }}
          >
            <IconMore size={12} />
          </button>
        </span>
        <span class="ny-sub">
          {s.agent ?? "removed agent"} ·{" "}
          <span class="ny-bad" data-tip="Claude subscription agents' schedules stop after 7 days unless you renew them">
            expired: renew or remove
          </span>
        </span>
        <span class="ny-actions">
          <button type="button" class="btn btn-sm btn-primary sch-approve" onClick={() => A.renewSchedule(s)}>Renew</button>
          <button type="button" class="btn btn-sm" onClick={() => A.removeSchedule(s)}>Remove…</button>
          <button
            type="button"
            class="btn btn-sm sch-dismiss"
            data-tip="Take it out of Needs you until it expires again"
            onClick={() => setPref("hiddenRuns", hideRun(prefs.value.hiddenRuns, s.id, expiredKey(s), schedules.peek().map((x) => x.id)))}
          >
            Hide
          </button>
        </span>
      </div>
    </div>
  );
}

/** A schedule whose last run failed, in Needs you: name, agent and next run, the outcome; click
 * (or Enter) shows its runs under it; ⋯ is the schedule's menu; Hide takes it out of the box
 * until a run fails again. From the second failure in a row the chip says so ("failed twice")
 * and the reason shows under it. */
function NeedsRun({ s, now }: { s: Schedule; now: number }) {
  const open = scheduleHistoryOpen.value.has(s.id);
  const last = s.last_run!;
  const next = nextLabel(s, now);
  const reason = runReason(last);
  const row = failingLabel(s);
  const toggle = () => A.toggleScheduleHistory(s.id);
  return (
    <>
      <div
        role="listitem"
        class={cx("ny-item ny-run", open && "open")}
        data-schedule={s.id}
        onKeyDown={(e) => {
          if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
            e.preventDefault();
            e.stopPropagation();
            const r = (e.target as HTMLElement).getBoundingClientRect();
            scheduleMenu(s, r.left + 24, r.bottom - 4, true);
          }
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          scheduleMenu(s, e.clientX, e.clientY);
        }}
      >
        {s.trigger ? <IconZap size={12} class="ny-icon sch-icon-trig" /> : <IconClock size={12} class="ny-icon" />}
        <div class="ny-text">
          <span class="ny-top">
            <button
              type="button"
              class="ny-name"
              aria-expanded={open}
              aria-label={`${s.name}, on ${s.agent ?? "a removed agent"}: ${row ? `${row}: ${s.failing!.reason}` : `last run ${OUTCOME_LABEL[last.outcome]}${reason ? ` (${reason})` : ""}`}. ${next.text}. Show its runs`}
              onClick={toggle}
            >
              <IconChevron size={10} class={cx("ny-chev", open && "open")} />
              <span class="ny-label">{s.name}</span>
            </button>
            <button
              type="button"
              class="sch-link ny-hide"
              data-tip="Take it out of Needs you until a run fails again"
              aria-label={`Hide ${s.name} until a run fails again`}
              onClick={() => setPref("hiddenRuns", hideRun(prefs.value.hiddenRuns, s.id, last.id, schedules.peek().map((x) => x.id)))}
            >
              Hide
            </button>
            <button
              type="button"
              class="ap-icon-btn ny-more"
              aria-label={`${s.name} menu`}
              aria-haspopup="menu"
              onClick={(e) => {
                const r = e.currentTarget.getBoundingClientRect();
                scheduleMenu(s, r.left, r.bottom + 4);
              }}
            >
              <IconMore size={12} />
            </button>
          </span>
          <span class="ny-sub">
            <span class="ny-agent">{s.agent ?? "removed agent"} · {next.text}</span>
            <span class={cx("sch-chip", "sch-bad")} data-outcome={last.outcome} data-tip={reason ?? undefined}>
              {row ?? OUTCOME_LABEL[last.outcome]}
            </span>
          </span>
          {row && (
            <span class="ny-sub ny-why" data-tip={`${s.failing!.reason} (failing since ${new Date(s.failing!.since).toLocaleString()})`}>
              {s.failing!.reason}
            </span>
          )}
        </div>
      </div>
      {open && <RunHistory s={s} now={now} />}
    </>
  );
}

/** An agent's schedules, in its card: proposals as cards, the others with their run history. */
export function ScheduleList({ list, now, label }: { list: Schedule[]; now: number; label: string }) {
  return (
    <div role="list" class="sch-list" aria-label={label}>
      {list.map((s) => <ScheduleRow key={s.id} s={s} now={now} />)}
    </div>
  );
}

/** Up / Down move through the schedule rows of one card or box. */
export function moveRow(e: KeyboardEvent) {
  e.preventDefault();
  const box = (e.currentTarget as HTMLElement).closest(".agent-card, .needs-you") ?? document;
  const rows = [...box.querySelectorAll<HTMLElement>(".sch-row, .sch-prop")];
  const i = rows.indexOf(e.currentTarget as HTMLElement);
  rows[i + (e.key === "ArrowDown" ? 1 : -1)]?.focus();
}

/** A waiting schedule's ⋯ menu: approve, edit first, or dismiss (a held change of one of yours:
 * remove it, with the usual question). Nothing else: it doesn't run until approved. */
function proposalMenu(s: Schedule, x: number, y: number, kb = false) {
  const proposal = !!s.made_by && s.made_by.approved_at === null;
  const fresh = proposal || (s.held?.what ?? []).includes("made");
  openMenu({
    x,
    y,
    minWidth: 180,
    select: kb ? 0 : undefined,
    items: [
      { header: proposal ? `${s.name} (proposed by ${s.made_by?.agent ?? "an agent"})` : `${s.name} (waits for your approval)` },
      { label: "Approve", run: () => A.approveSchedule(s) },
      { label: "Edit…", hint: "then approve", run: () => A.editSchedule(s.id) },
      "sep",
      fresh
        ? { label: "Dismiss", danger: true, run: () => A.dismissProposal(s) }
        : { label: "Remove…", danger: true, run: () => A.removeSchedule(s) },
    ],
  });
}

function scheduleMenu(s: Schedule, x: number, y: number, kb = false) {
  if (isProposal(s)) return proposalMenu(s, x, y, kb);
  const open = scheduleHistoryOpen.value.has(s.id);
  const over = s.status === "done" || isExpired(s, Date.now()) || s.next_run === null;
  openMenu({
    x,
    y,
    minWidth: 190,
    select: kb ? 0 : undefined,
    items: [
      { header: s.name },
      { label: "Edit…", run: () => A.editSchedule(s.id) },
      { label: "Run now", hint: s.trigger ? "without an event" : "outside its timing", run: () => A.runScheduleNow(s) },
      ...(s.url
        ? [
          { label: "Copy trigger command", hint: "curl, with its secret", run: () => A.copyTriggerCommand(s) },
          { label: "New secret…", run: () => A.rotateTriggerSecret(s) },
        ]
        : []),
      ...(s.note && !s.note.triggers
        ? [{ label: `Allow triggers on ${s.note.title}`, run: () => A.setNoteTriggers(s.note!.id, true) }]
        : []),
      "sep",
      { label: s.paused ? "Resume" : "Pause", run: () => A.pauseSchedule(s, !s.paused) },
      ...(s.trigger ? [] : [{
        label: s.skip_next ? "Don't skip next run" : "Skip next run",
        hint: !s.skip_next && s.next_run !== null && !over ? nextWhen(s.next_run, Date.now()) : undefined,
        disabled: !s.skip_next && (over || s.paused),
        run: () => A.skipNextRun(s, !s.skip_next),
      }]),
      ...(s.expires_at !== null ? [{ label: "Renew", hint: "7 more days", run: () => A.renewSchedule(s) }] : []),
      { label: "History", checked: open, run: () => A.toggleScheduleHistory(s.id) },
      "sep",
      { label: "Remove…", danger: true, run: () => A.removeSchedule(s) },
    ],
  });
}

/** A schedule waiting for you: an agent's proposal, or one made or changed outside Muster's
 * window (the command line, a script: `held`). What will run, when, on which agent, why, and
 * what it would use, with Approve, Edit and Dismiss (Remove for a held change of one of yours).
 * It never runs before you approve it. */
function ProposalCard({ s, now }: { s: Schedule; now: number }) {
  const m = s.made_by && s.made_by.approved_at === null ? s.made_by : null;
  const held = !m ? s.held ?? null : null;
  const fresh = !!m || (held?.what ?? ["made"]).includes("made");
  const since = m?.at ?? held?.at ?? s.updated_at;
  const sub = s.estimate?.billing === "claude_subscription";
  const facts = proposalFacts(s, browserZone());
  const when = facts[0].value;
  const steps = thenSteps(s.then);
  /** "Show all" unfolds the steps' prompts too. */
  const long = promptIsLong(s.prompt) || steps.some((st) => promptIsLong(st.prompt));
  /** A long prompt shows its start; "Show all" (or the keyboard, in the focusable box) the rest. */
  const [whole, setWhole] = useState(false);
  const promptId = useId();
  const by = m ? `Proposed by ${m.agent}` : heldHeadline(s);
  const replaces = replacesLine(s, schedules.value);
  const more = steps.length ? ` Then ${steps.length} more ${steps.length === 1 ? "step" : "steps"}.` : "";
  const label = `${by}: ${s.name}, ${when}, on ${s.agent ?? "a removed agent"}.${more}${replaces ? ` ${replaces}` : ""} Waiting for your approval.`;
  return (
    <div
      role="listitem"
      class="sch-prop"
      data-schedule={s.id}
      tabIndex={0}
      aria-label={label}
      onKeyDown={(e) => {
        // The menu key from the card or any of its buttons: its own menu.
        if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
          e.preventDefault();
          e.stopPropagation();
          const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
          return proposalMenu(s, r.left + 24, r.top + 24, true);
        }
        if (e.target !== e.currentTarget) return;
        if (e.key === "ArrowDown" || e.key === "ArrowUp") moveRow(e);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        proposalMenu(s, e.clientX, e.clientY);
      }}
    >
      <div class="sch-prop-head">
        <IconSpark size={12} class="sch-prop-icon" />
        <span class="sch-prop-by">
          {m ? <>Proposed by <b>{m.agent}</b></> : heldHeadline(s)} ·{" "}
          <span data-tip={new Date(since).toLocaleString()}>{nextWhenPast(since, now)}</span>
        </span>
      </div>
      <div class="sch-prop-name">{s.name}</div>
      <dl class="sch-prop-facts">
        {facts.map((f) => (
          <div key={f.label} class="sch-prop-fact">
            <dt>{f.label}</dt> <dd>{f.value}</dd>
          </div>
        ))}
        <div class="sch-prop-fact sch-prop-fact-block">
          <dt>Prompt</dt>
          <dd>
            {/* Focusable, so the keyboard scrolls it (WebKit doesn't focus a scrolling box itself). */}
            <pre
              id={promptId}
              class={cx("sch-prop-prompt", whole && "whole")}
              tabIndex={0}
              role="region"
              aria-label={`The prompt ${m ? `${m.agent} proposes` : "it would send"}${long && !whole ? " (scroll, or Show all)" : ""}`}
            >
              {s.prompt}
            </pre>
            {long && (
              <button
                type="button"
                class="sch-link sch-prop-more"
                aria-controls={promptId}
                aria-expanded={whole}
                onClick={() => setWhole(!whole)}
              >
                {whole
                  ? "Show less"
                  : promptIsLong(s.prompt)
                  ? `Show all (${s.prompt.split("\n").length} lines${steps.length ? ", and the steps'" : ""})`
                  : "Show all of the steps' prompts"}
              </button>
            )}
          </dd>
        </div>
        {steps.length > 0 && (
          <div class="sch-prop-fact sch-prop-fact-block">
            <dt>Then</dt>
            <dd>
              {/* Every step, nested ones indented under the step they follow: approving lets all of them run. */}
              <ol class="sch-prop-steps">
                {steps.map((st, i) => (
                  <li key={i} class="sch-prop-step" style={{ marginLeft: `${st.depth * 14}px` }}>
                    <span class="sch-prop-step-when">{st.when}:</span>{" "}
                    {st.agent === null ? "notify you" : <>ask <b>{st.agent}</b></>}
                    {st.agent !== null && (
                      <pre
                        class={cx("sch-prop-prompt", "sch-prop-step-prompt", whole && "whole")}
                        tabIndex={0}
                        role="region"
                        aria-label={`What it asks ${st.agent}`}
                      >
                        {st.prompt}
                      </pre>
                    )}
                  </li>
                ))}
              </ol>
            </dd>
          </div>
        )}
        {m?.reason && (
          <div class="sch-prop-fact">
            <dt>Why</dt> <dd class="sch-prop-reason" data-tip={`${m.agent}'s own words`}>{m.reason}</dd>
          </div>
        )}
        {replaces && (
          <div class="sch-prop-fact sch-prop-replaces">
            <dt>Replaces</dt> <dd>{replaces}</dd>
          </div>
        )}
        {held && (
          <div class="sch-prop-fact">
            <dt>Why</dt>
            <dd class="sch-prop-reason">
              Waits for your approval: {held.why}. Until you approve it, it doesn't run.
            </dd>
          </div>
        )}
        {s.estimate && (
          <div class="sch-prop-fact sch-prop-fact-block">
            <dt>Use</dt>
            <dd class="sch-prop-use">
              {(s.estimate.lines ?? [s.estimate.text]).map((l, i) => (
                <span key={i} class={cx("sch-prop-use-line", i === 1 && sub && "sub", i === 2 && "cap")}>
                  {i === 1 && sub && <IconShieldAlert size={11} />}
                  {l}
                </span>
              ))}
            </dd>
          </div>
        )}
      </dl>
      <div class="sch-prop-actions">
        <button type="button" class="btn btn-sm btn-primary sch-approve" onClick={() => A.approveSchedule(s)}>
          Approve
        </button>
        <button type="button" class="btn btn-sm" onClick={() => A.editSchedule(s.id)}>Edit…</button>
        {fresh
          ? <button type="button" class="btn btn-sm sch-dismiss" onClick={() => A.dismissProposal(s)}>Dismiss</button>
          : <button type="button" class="btn btn-sm sch-dismiss" onClick={() => A.removeSchedule(s)}>Remove…</button>}
      </div>
    </div>
  );
}

/** "today 10:02", "yesterday 18:40", "Mon 09:00": when a proposal was made. */
function nextWhenPast(ms: number, now: number): string {
  const d = new Date(ms), n = new Date(now);
  const hm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  if (d.toDateString() === n.toDateString()) return `today ${hm}`;
  const y = new Date(n.getFullYear(), n.getMonth(), n.getDate() - 1, 12);
  if (d.toDateString() === y.toDateString()) return `yesterday ${hm}`;
  return nextWhen(ms, now);
}

function ScheduleRow({ s, now }: { s: Schedule; now: number }) {
  if (isProposal(s) && (s.made_by || isHeld(s))) return <ProposalCard s={s} now={now} />;
  return <TimedRow s={s} now={now} />;
}

function TimedRow({ s, now }: { s: Schedule; now: number }) {
  const open = scheduleHistoryOpen.value.has(s.id);
  const next = nextLabel(s, now);
  const exp = expiresLabel(s, now);
  const watch = watchLabel(s);
  const made = madeByLabel(s);
  const last = s.last_run;
  const allPaused = !!scheduleSettings.value?.paused;
  const toggle = () => A.toggleScheduleHistory(s.id);
  const renew = (e: Event) => {
    e.stopPropagation();
    A.renewSchedule(s);
  };
  const reading = readingWithZone(s, browserZone());
  const label = [
    s.name,
    reading,
    made?.tip,
    windowLabel(s, true),
    next.text,
    watch && `${watch.text}: ${watch.tip}`,
    exp,
    last ? `last run ${OUTCOME_LABEL[last.outcome]}` : "no runs yet",
  ].filter(Boolean).join(", ");
  return (
    <>
      <div
        role="listitem"
        class={cx("sch-row", open && "open", s.paused && "paused", next.tone !== "next" && "idle")}
        data-schedule={s.id}
        tabIndex={0}
        aria-expanded={open}
        aria-label={label}
        data-tip={`${reading}${allPaused && next.tone === "next" ? " · all schedules are paused" : ""}`}
        onClick={toggle}
        onKeyDown={(e) => {
          // The menu key from the row or its buttons (⋯, Renew): the schedule's menu.
          if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
            e.preventDefault();
            e.stopPropagation();
            const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
            return scheduleMenu(s, r.left + 24, r.bottom - 4, true);
          }
          if (e.target !== e.currentTarget) return;
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            toggle();
          } else if (e.key === "ArrowDown" || e.key === "ArrowUp") moveRow(e);
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          scheduleMenu(s, e.clientX, e.clientY);
        }}
      >
        {s.trigger ? <IconZap size={12} class="sch-icon sch-icon-trig" /> : <IconClock size={12} class="sch-icon" />}
        <span class="sch-text">
          <span class="sch-name">{s.name}</span>
          <span class="sch-sub">
            {next.tone === "paused" && s.paused
              ? <span class="sch-badge">paused</span>
              : <span class={cx("sch-next", next.tone, allPaused && next.tone === "next" && "held")}>{next.text}</span>}
            {made && <span class="sch-made" data-tip={made.tip}>{made.text}</span>}
            {watch && <span class="sch-chip sch-bad sch-watch" data-tip={watch.tip}>{watch.text}</span>}
            {next.tone === "expired" && s.expires_at !== null && (
              <button type="button" class="sch-link" onClick={renew}>Renew</button>
            )}
            {last && (
              <span class={cx("sch-chip", "sch-" + outcomeTone(last.outcome))} data-outcome={last.outcome}>
                {OUTCOME_LABEL[last.outcome]}
              </span>
            )}
          </span>
          {windowLabel(s) && <span class="sch-window" data-tip={windowLabel(s, true)}>{windowLabel(s)}</span>}
          {watch && watch.tip && <span class="sch-watch-detail">{watch.tip}</span>}
          {exp && (
            <span class="sch-expires">
              {exp} ·{" "}
              <button type="button" class="sch-link" onClick={renew}>Renew</button>
            </span>
          )}
        </span>
        <button
          type="button"
          class="ap-more sch-more"
          aria-label={`${s.name} menu`}
          onClick={(e) => {
            e.stopPropagation();
            const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
            scheduleMenu(s, r.left, r.bottom + 4);
          }}
        >
          <IconMore size={13} />
        </button>
      </div>
      {open && <RunHistory s={s} now={now} />}
    </>
  );
}

function RunHistory({ s, now }: { s: Schedule; now: number }) {
  const h = scheduleRuns.value.get(s.id);
  const loading = !h || h.loading;
  const runs = h?.runs ?? [];
  // Older runs stays focusable while a page loads (aria-disabled, not disabled, which would drop
  // focus). The last page or an error removes it: if it had focus just before, focus goes to this
  // list instead of falling to the page. Read before each commit, so leaving it is never undone.
  const box = useRef<HTMLDivElement>(null);
  const older = useRef<HTMLButtonElement>(null);
  const hasOlder = !!(h?.more && !h.error);
  const olderHadFocus = !!older.current && document.activeElement === older.current;
  useEffect(() => {
    if (olderHadFocus && !hasOlder && (!document.activeElement || document.activeElement === document.body)) {
      box.current?.focus();
    }
  });
  return (
    <div ref={box} tabIndex={-1} role="listitem" class="sch-runs" aria-label={`Runs of ${s.name}`}>
      {loading && runs.length === 0 && <span class="sch-runs-note"><Spinner size={10} /> Loading runs…</span>}
      {h && !h.loading && !h.error && runs.length === 0 && <span class="sch-runs-note">No runs yet.</span>}
      {withSteps(runs).map(({ run, depth }) => <RunEntry key={run.id} r={run} now={now} depth={depth} />)}
      {h?.error && !h.loading && (
        <span class="sch-runs-note sch-runs-err">
          Couldn't load runs.{" "}
          <button type="button" class="sch-link" data-tip={h.error} onClick={() => loadScheduleRuns(s.id)}>
            Try again
          </button>
        </span>
      )}
      {hasOlder && (
        <button
          ref={older}
          type="button"
          class="ap-older sch-older"
          aria-disabled={h!.loading || undefined}
          onClick={() => !h!.loading && loadScheduleRuns(s.id, true)}
        >
          {h!.loading ? <Spinner size={10} /> : null} Older runs
        </button>
      )}
    </div>
  );
}

function RunEntry({ r, now, depth = 0 }: { r: ScheduleRun; now: number; depth?: number }) {
  const tone = outcomeTone(r.outcome);
  const kind = runKindLabel(r);
  // A triggered run says what happened (its first line), unless it has a reason of its own.
  const happened = r.kind === "triggered" && r.event
    ? r.event.text.split("\n").find((l) => l.trim() && !l.startsWith("(earlier")) ?? null
    : null;
  const reason = runReason(r) ?? (happened && r.event && r.event.count > 1 ? `${happened} (+${r.event.count - 1} more)` : happened);
  // The message's live copy (a cold start is marked once the prompt is typed in).
  const msg = (r.msg_id !== null ? agentMessages.value.find((m) => m.id === r.msg_id) : undefined) ?? r.message;
  const cold = msg?.cold_idle_ms ?? null;
  const body = (
    <>
      <span class="sch-run-top">
        <span class={cx("sch-dot", "sch-" + tone)} aria-hidden="true" />
        <span class="sch-run-line">{runLine(r, now)}</span>
      </span>
      {(kind || reason || r.late_reply || cold !== null) && (
        <span class="sch-run-reason">
          {kind && <span class="ap-chip">{kind}</span>}
          {cold !== null && (
            <span
              class="ap-chip ap-chip-cold"
              data-tip={`Sent after ${idleText(cold)} idle: the agent likely re-read its whole conversation uncached`}
            >
              cold start
            </span>
          )}
          {r.late_reply && <span class="ap-chip" data-tip="The reply came after the run stopped waiting">late reply</span>}
          {reason}
        </span>
      )}
    </>
  );
  const cls = cx("sch-run", "sch-run-" + tone, (depth > 0 || r.kind === "chain") && "sch-run-step");
  if (!r.message) return <div class={cls} data-run={r.id}>{body}</div>;
  return (
    <button
      type="button"
      class={cx(cls, "has-msg")}
      data-run={r.id}
      data-tip="Show the message and its reply"
      onClick={() => A.openRunMessage(r)}
    >
      {body}
    </button>
  );
}

// ---------------- New / Edit schedule ----------------

/** A label and a row of segmented buttons (a radio group), inside a `.field`. */
function Seg<T extends string>(
  { label, value, options, onChange }: {
    label: string;
    value: T;
    options: { v: T; label: string }[];
    onChange: (v: T) => void;
  },
) {
  const id = useId();
  // One Tab stop (the chosen option); arrows, Home and End move and pick, as Permissions' do.
  const move = (e: KeyboardEvent) => {
    const i = Math.max(0, options.findIndex((o) => o.v === value));
    const to = segStep(i, options.length, e.key);
    if (to === null) return;
    e.preventDefault();
    onChange(options[to].v);
    const group = e.currentTarget as HTMLElement;
    requestAnimationFrame(() => group.querySelector<HTMLElement>(".seg-btn.on")?.focus());
  };
  return (
    <>
      <span class="field-label" id={id}>{label}</span>
      <div class="seg sch-seg" role="radiogroup" aria-labelledby={id} onKeyDown={move}>
        {options.map((o) => (
          <button
            key={o.v}
            type="button"
            role="radio"
            aria-checked={value === o.v}
            tabIndex={value === o.v ? 0 : -1}
            data-value={o.v}
            class={cx("seg-btn", value === o.v && "on")}
            onClick={() => onChange(o.v)}
          >
            {o.label}
          </button>
        ))}
      </div>
    </>
  );
}

interface Draft {
  agent: string;
  name: string;
  prompt: string;
  /** "At a time" or "When something happens" (a trigger). */
  mode: "time" | "event";
  when: WhenDraft;
  trig: TriggerDraft;
  then: ThenDraft;
  tz: string;
  missed: Schedule["missed"];
  conversation: Schedule["conversation"];
  notify: Schedule["notify"];
  noteOn: boolean;
  noteTitle: string;
  /** null: the agent's default (on for Claude subscription agents), until changed. */
  quiet: boolean | null;
  cap: string;
  start: string;
  end: string;
  maxRuns: string;
}

const browserZone = () => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "";
  } catch {
    return "";
  }
};

function draftOf(s: Schedule | undefined, agent: string, now: number): Draft {
  if (!s) {
    const tz = browserZone() || scheduleSettings.value?.tz || "";
    return {
      agent,
      name: "",
      prompt: "",
      mode: "time",
      when: blankWhen(now, tz),
      trig: blankTrigger(),
      then: blankThen(),
      tz,
      missed: "auto",
      conversation: "continue",
      notify: "on_failure",
      noteOn: false,
      noteTitle: "",
      quiet: null,
      cap: "",
      start: "",
      end: "",
      maxRuns: "",
    };
  }
  return {
    agent: s.agent ?? "",
    name: s.name,
    prompt: s.prompt,
    mode: isTrigger(s.when) ? "event" : "time",
    // A one-off shows at its wall-clock time in the schedule's own zone.
    when: draftOfWhen(s.when, blankWhen(now, s.tz), s.tz),
    trig: draftOfTrigger(s.when, blankTrigger()),
    then: draftOfThen(s.then),
    tz: s.tz,
    missed: s.missed,
    conversation: s.conversation,
    notify: s.notify,
    noteOn: s.note_id !== null,
    noteTitle: s.note_title ?? "",
    quiet: s.quiet_hours,
    cap: s.daily_cap ? String(s.daily_cap) : "",
    start: s.starts_at == null ? "" : localInput(s.starts_at, s.tz),
    end: s.ends_at == null ? "" : localInput(s.ends_at, s.tz),
    maxRuns: s.max_runs == null ? "" : String(s.max_runs),
  };
}

const groupLabel = (g: AgentChoice["group"], work: string) =>
  g === "unattended"
    ? `Best for ${work} work: Codex and OpenRouter`
    : g === "claude"
    ? "Claude subscription (you opted in)"
    : `Don't take ${work} work`;

const MINUTES = Array.from({ length: 60 }, (_, i) => i);

/** What the dialog keeps while Scheduling settings is open over it (`A.scheduleSettingsDialog`
 * with a way back): the fields as typed, as they were when it first opened, and "More". */
interface KeptDraft {
  d: Draft;
  initial: Draft;
  more: boolean;
}

export function ScheduleDialog(
  { id, agent: wanted, keep, Modal, close }: { id?: number; agent?: string; keep?: unknown; Modal: ModalT; close: () => void },
) {
  const editing = id !== undefined;
  const sched = editing ? schedules.value.find((s) => s.id === id) : undefined;
  const kept = keep as KeptDraft | undefined;
  const timeChoices = useMemo(() => scheduleAgents(agents.value), [agents.value]);
  const [d, setD] = useState<Draft>(() => kept?.d ?? draftOf(sched, defaultScheduleAgent(timeChoices, wanted), Date.now()));
  /** The fields as the dialog opened: Save sends `when` only when the timing controls changed. */
  const [initial] = useState(kept?.initial ?? d);
  const [preview, setPreview] = useState<SchedulePreview | null>(null);
  const [pErr, setPErr] = useState<string | null>(null);
  const [pBusy, setPBusy] = useState(false);
  /** Asks the backend again (after "Allow triggers" on the watched note). */
  const [pAgain, setPAgain] = useState(0);
  // Opens by itself when something in it is set: a cap, another time zone, follow-up steps.
  const [more, setMore] = useState(() =>
    kept?.more ??
      (!!sched &&
        (!!d.start || !!d.end || !!d.maxRuns || sched.daily_cap !== null || sched.tz !== browserZone() || !!d.then.okAgent || d.then.failMode !== "none"))
  );
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  const agentRef = useRef<HTMLSelectElement>(null);
  const seq = useRef(0);
  const uid = useId();
  const set = (p: Partial<Draft>) => setD((x) => ({ ...x, ...p }));
  const setWhen = (p: Partial<WhenDraft>) => setD((x) => ({ ...x, when: { ...x.when, ...p } }));
  const setTrig = (p: Partial<TriggerDraft>) => setD((x) => ({ ...x, trig: { ...x.trig, ...p } }));
  const setThen = (p: Partial<ThenDraft>) => setD((x) => ({ ...x, then: { ...x.then, ...p } }));

  /** Triggers and "Then…" (Phase 2 backends: their settings carry the OpenRouter spend). */
  const phase2 = !!scheduleSettings.value?.spend || sched?.trigger !== undefined;
  /** File triggers (Phase 3 backends: their settings carry the watched folders). */
  const watched = scheduleSettings.value?.watch_folders ?? [];
  const phase3 = scheduleSettings.value?.watch_folders !== undefined;
  const proposal = !!sched && isProposal(sched);
  const event = d.mode === "event";
  /** A file trigger, but no folder may be watched yet (the default): it can't be saved. */
  const noWatched = event && d.trig.kind === "files" && phase3 && watched.length === 0;
  const origin = event ? "webhook" : "schedule";
  const choices = useMemo(() => scheduleAgents(agents.value, origin), [agents.value, origin]);
  const chosen = agents.value.find((a) => a.name === d.agent);
  const choice = choices.find((c) => c.agent.name === d.agent);
  const subClaude = !!chosen && isSubscriptionClaude(chosen);
  const eligible = choices.filter((c) => c.group !== "off");
  const wantedOff = !editing && wanted && choices.find((c) => c.agent.name === wanted)?.group === "off";
  const noteList = [...notes.value.values()];
  const w = event ? whenOfTrigger(d.trig, noteList) : whenOfDraft(d.when);
  const whenKey = "when" in w ? JSON.stringify(w.when) : "";
  const steps = thenOfDraft(d.then, sched?.then);
  const stepAgentNames = [d.then.okAgent, d.then.failMode === "ask" ? d.then.failAgent : ""].filter(Boolean);
  const quietOn = d.quiet ?? preview?.quiet_hours_default ?? subClaude;
  const cap = parseCap(d.cap);
  // Keep the original milliseconds (including a repeated DST hour) on unrelated edits.
  const bound = (value: string, was: string, ms?: number | null) =>
    value === was && d.tz === initial.tz ? ms ?? null : value || null;
  const limits = {
    starts_at: bound(d.start, initial.start, sched?.starts_at),
    ends_at: bound(d.end, initial.end, sched?.ends_at),
    max_runs: d.maxRuns ? Number(d.maxRuns) : null,
  };
  const limitError = d.maxRuns && (!/^\d+$/.test(d.maxRuns) || Number(d.maxRuns) < 1 || Number(d.maxRuns) > 10000)
    ? "Max runs must be a whole number from 1 to 10,000."
    : d.start && d.end && d.start >= d.end && (d.start !== initial.start || d.end !== initial.end)
    ? "Start must be before end."
    : "";
  const settings = scheduleSettings.value;
  /** The zone the times are read in (a one-off's date and time too). */
  const zone = d.tz.trim() || browserZone() || "this computer's time zone";
  const quietHours = settings ? `${settings.quiet_start}–${settings.quiet_end}` : "";

  useLayoutEffect(() => {
    if (editing || !d.agent) agentRef.current?.focus();
    else promptRef.current?.focus();
  }, []);

  // What the timing means, as the backend reads it (debounced; a newer answer always wins).
  useEffect(() => {
    const mine = ++seq.current;
    if (!("when" in w)) {
      setPreview(null);
      setPErr(null);
      return;
    }
    setPBusy(true);
    const t = setTimeout(() => {
      rpc.call<SchedulePreview>("schedule.preview", {
        when: w.when,
        tz: d.tz.trim() || undefined,
        quiet_hours: d.quiet ?? undefined,
        agent: d.agent || undefined,
        id: sched?.id,
        ...limits,
        then_agents: stepAgentNames,
      }).then((p) => {
        if (seq.current !== mine) return;
        setPreview(p);
        setPErr(null);
      }).catch((e) => {
        if (seq.current !== mine) return;
        setPreview(null);
        setPErr(e instanceof Error ? e.message : String(e));
      }).finally(() => {
        if (seq.current === mine) setPBusy(false);
      });
    }, 250);
    return () => clearTimeout(t);
  }, [whenKey, d.tz, d.start, d.end, d.maxRuns, d.quiet, d.agent, pAgain, stepAgentNames.join("\n")]);

  if (editing && !sched) return null;

  const note = noteChoice(d.noteOn, d.noteTitle, noteList);
  const noteBad = d.noteOn && !d.noteTitle.trim();
  /** What Save sends as `when`: a changed trigger, a switch between time and event, or the
   * timing controls' own rule. */
  const whenForSave = (): WhenInput | null => {
    if (!("when" in w)) return null;
    if (d.mode !== initial.mode) return w.when;
    if (event) {
      const was = whenOfTrigger(initial.trig, noteList);
      return "when" in was && JSON.stringify(was.when) === JSON.stringify(w.when) ? null : w.when;
    }
    return whenToSend(initial.when, d.when, d.tz.trim() !== initial.tz.trim());
  };

  // Finished schedules still allow unrelated edits without moving the window.
  const keepFinished = sched && nextLabel(sched, Date.now()).tone === "done" && whenForSave() === null &&
    d.tz === initial.tz && d.start === initial.start && d.end === initial.end && d.maxRuns === initial.maxRuns;
  const needsSlot = !event && !keepFinished && !!(d.start || d.end || d.maxRuns);
  const emptyWindow = needsSlot && !pBusy && preview?.next.length === 0;
  const limitHint = limitError || (emptyWindow ? "No run falls inside these dates or run limit." : "");
  const showCompleted = sched && (sched.max_runs != null || d.maxRuns || (sched.runs_completed ?? 0) > 0);
  const canSave = !busy && !limitHint && (!needsSlot || (!pBusy && !!preview)) &&
    (editing || !preview?.expiry_warning) && !!d.prompt.trim() && "when" in w && !("error" in cap) && !noteBad && "then" in steps &&
    !noWatched && (editing || (!!choice && choice.group !== "off"));

  const save = async () => {
    if (!canSave || !("when" in w) || "error" in cap || !("then" in steps)) return;
    setBusy(true);
    setErr(null);
    const fields: ScheduleFields = {
      name: d.name,
      prompt: d.prompt,
      // Unchanged timing controls send no `when`: a stored `@daily` stays `@daily`.
      when: whenForSave(),
      then: phase2 ? steps.then : undefined,
      tz: d.tz,
      missed: d.missed,
      conversation: d.conversation,
      notify: d.notify,
      note,
      quiet_hours: quietOn,
      daily_cap: cap.cap,
      ...limits,
    };
    try {
      if (!sched) {
        const s = await rpc.call<Schedule>("schedule.create", {
          agent: d.agent,
          prompt: d.prompt,
          when: w.when,
          name: d.name.trim() || undefined,
          tz: d.tz.trim() || undefined,
          missed: d.missed,
          conversation: d.conversation,
          notify: d.notify,
          note: note ?? undefined,
          // Left alone, the backend's default for the agent (on for Claude subscription agents).
          quiet_hours: d.quiet ?? undefined,
          // Left empty for a trigger: the backend's default cap (10 a day).
          daily_cap: cap.cap ?? undefined,
          starts_at: limits.starts_at ?? undefined,
          ends_at: limits.ends_at ?? undefined,
          max_runs: limits.max_runs ?? undefined,
          then: steps.then ?? undefined,
        });
        knowSchedule(s);
        close();
        A.revealSidebar();
        if (!A.heldToast(s)) toast(
          "success",
          s.trigger
            ? `${s.name} for ${s.agent ?? d.agent}: ${s.reading.replace(/^When /, "runs when ")}.`
            : `Scheduled ${s.name} for ${s.agent ?? d.agent}${s.next_run !== null ? `: next ${nextWhen(s.next_run, Date.now())}` : ""}.`,
        );
        return;
      }
      const patch = schedulePatch(sched, fields);
      if (Object.keys(patch).length) {
        const s = await rpc.call<Schedule>("schedule.update", { id: sched.id, ...patch });
        knowSchedule(s);
        if (sched.status === "held" || !A.heldToast(s)) toast("success", "Saved.", 2500);
      }
      // As Cancel: back to the card's button that opened it, else the terminal.
      close();
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  const work = event ? "triggered" : "scheduled";
  const tick = event ? "Webhook (triggered)" : "Schedule";

  /** Why some agents are greyed out (hover text and screen-reader description of the picker). */
  const offHint = !wantedOff && choices.some((c) => c.group === "off")
    ? `Greyed-out agents don't take ${work} work; tick ${tick} in their Edit agent to use them.`
    : null;
  const agentField = editing
    ? (
      <span
        class="pill sch-agent-fixed"
        aria-label={`Agent: ${sched!.agent ?? "(removed)"}${chosen?.provider === "openrouter" ? ", on OpenRouter, pay per use" : ""}`}
      >
        {chosen && <span class={cx("ap-kind", "ap-kind-" + chosen.kind)}>{KIND_LABEL[chosen.kind]}</span>}
        {sched!.agent ?? "(removed)"}
        {chosen?.provider === "openrouter" && <span class="pill-note">OpenRouter, pay per use</span>}
      </span>
    )
    : eligible.length === 0
    ? (
      <div class="field">
        <span class="field-label">Agent</span>
        <div class="sch-none" role="note">
          <p>
            None of your agents takes {work} work yet. A Codex agent made from the Background worker template is
            the usual fit.
          </p>
          <button type="button" class="btn btn-sm" onClick={() => A.newAgentDialog("worker")}>New agent…</button>
        </div>
        {choices.length > 0 && (
          <span class="field-hint">Or tick {tick} under "Takes messages started by" in an agent's Edit agent.</span>
        )}
      </div>
    )
    : (
      <PillSelect
        icon={<IconAgents size={13} />}
        k="Agent"
        label="Agent"
        value={d.agent}
        selectRef={agentRef}
        selectClass="sch-agent"
        class={d.agent ? "set" : undefined}
        tip={offHint ?? undefined}
        describedBy={offHint ? `${uid}-agent` : undefined}
        onChange={(agent) => set({ agent, quiet: null })}
        options={[
          ...(!d.agent ? [{ value: "", label: "Pick an agent" }] : []),
          ...(["unattended", "claude", "off"] as const).flatMap((g) =>
            choices.filter((c) => c.group === g).map((c) => ({
              value: c.agent.name,
              label: `${c.agent.name} (${KIND_LABEL[c.agent.kind]}${
                c.agent.provider === "openrouter" ? " on OpenRouter, pay per use" : ""
              })`,
              short: c.agent.provider === "openrouter" ? `${c.agent.name} · OpenRouter, pay per use` : c.agent.name,
              disabled: g === "off",
              group: groupLabel(g, work),
            }))
          ),
        ]}
      />
    );

  const whenInputs = (() => {
    const time = (
      <input
        class="sch-time"
        value={d.when.time}
        aria-label="Time of day"
        placeholder="09:00"
        inputMode="numeric"
        aria-invalid={!parseTime(d.when.time)}
        onInput={(e) => setWhen({ time: (e.target as HTMLInputElement).value })}
      />
    );
    switch (d.when.preset) {
      case "hourly":
        return (
          <>
            <span class="sch-at">at minute</span>
            <span class="select-wrap sch-minute">
              <select
                aria-label="Minute past the hour"
                value={String(d.when.minute)}
                onChange={(e) => setWhen({ minute: Number(e.currentTarget.value) })}
              >
                {MINUTES.map((m) => <option key={m} value={String(m)}>:{String(m).padStart(2, "0")}</option>)}
              </select>
              <IconChevronDown size={14} />
            </span>
          </>
        );
      case "daily":
      case "weekdays":
        return <><span class="sch-at">at</span>{time}</>;
      case "weekly":
        return (
          <>
            <span class="sch-at">on</span>
            <span class="select-wrap sch-day">
              <select
                aria-label="Day of the week"
                value={String(d.when.day)}
                onChange={(e) => setWhen({ day: Number(e.currentTarget.value) })}
              >
                {[1, 2, 3, 4, 5, 6, 0].map((i) => <option key={i} value={String(i)}>{DAY_NAMES[i]}</option>)}
              </select>
              <IconChevronDown size={14} />
            </span>
            <span class="sch-at">at</span>
            {time}
          </>
        );
      case "once":
        return (
          <>
            <input
              type="datetime-local"
              class="sch-once"
              aria-label={`Date and time, in ${zone}`}
              value={d.when.once}
              onInput={(e) => setWhen({ once: (e.target as HTMLInputElement).value })}
            />
            <span class="sch-at sch-zone" data-tip="The time zone it's read in: change it under More options">
              in <span class="sch-zone-name">{zone}</span>
            </span>
          </>
        );
      case "custom":
        return (
          <input
            class="sch-cron"
            value={d.when.cron}
            aria-label="Cron line"
            placeholder="0 9 * * 1-5"
            spellcheck={false}
            onInput={(e) => setWhen({ cron: (e.target as HTMLInputElement).value })}
          />
        );
      default:
        return null;
    }
  })();

  /** "When something happens": the event picker and its fields. */
  const num = (cls: string, value: string, label: string, onInput: (v: string) => void) => (
    <input
      class={cx("sch-num", cls)}
      value={value}
      inputMode="numeric"
      aria-label={label}
      onInput={(e) => onInput((e.target as HTMLInputElement).value)}
    />
  );
  const triggerInputs = (() => {
    const t = d.trig;
    switch (t.kind) {
      case "note":
        return (
          <>
            <span class="select-wrap sch-trig-note-wrap">
              <select
                class="sch-trig-note"
                aria-label="The note to watch"
                value={t.note === null ? "" : String(t.note)}
                onChange={(e) => setTrig({ note: e.currentTarget.value ? Number(e.currentTarget.value) : null })}
              >
                {t.note === null && <option value="">Pick a note</option>}
                {noteOptions(noteList).map((o) => <option key={o.id} value={String(o.id)}>{o.label}</option>)}
              </select>
              <IconChevronDown size={14} />
            </span>
            <span class="sch-at">after</span>
            {num("sch-trig-quiet", t.quiet, "Minutes of quiet after the last edit", (quiet) => setTrig({ quiet }))}
            <span class="sch-at">minutes of quiet</span>
          </>
        );
      case "git":
        return (
          <>
            <input
              class="sch-trig-repo"
              value={t.repo}
              aria-label="The repository's folder"
              placeholder="~/projects/muster"
              spellcheck={false}
              onInput={(e) => setTrig({ repo: (e.target as HTMLInputElement).value })}
            />
            <span class="sch-at">branch</span>
            <input
              class="sch-trig-branch"
              value={t.branch}
              aria-label="Branch"
              placeholder="master"
              spellcheck={false}
              onInput={(e) => setTrig({ branch: (e.target as HTMLInputElement).value })}
            />
          </>
        );
      case "pr_opened":
      case "ci_failed":
        return (
          <>
            <input
              class="sch-trig-gh"
              value={t.ghRepo}
              aria-label="GitHub repository, OWNER/NAME"
              placeholder="owner/repo"
              spellcheck={false}
              onInput={(e) => setTrig({ ghRepo: (e.target as HTMLInputElement).value })}
            />
            {t.kind === "ci_failed" && (
              <>
                <span class="sch-at">on</span>
                <input
                  class="sch-trig-branch"
                  value={t.ghBranch}
                  aria-label="Only CI on this branch (empty: any branch)"
                  placeholder="any branch"
                  spellcheck={false}
                  onInput={(e) => setTrig({ ghBranch: (e.target as HTMLInputElement).value })}
                />
              </>
            )}
            <span class="sch-at">checked every</span>
            {num("sch-trig-every", t.every, "Minutes between checks", (every) => setTrig({ every }))}
            <span class="sch-at">min</span>
          </>
        );
      case "url":
        return (
          <>
            <span class="sch-at">named</span>
            <input
              class="sch-trig-name"
              value={t.name}
              aria-label="Trigger name (goes in the URL)"
              placeholder={slug(d.name || d.prompt.split("\n")[0] || "") || "deploy-done"}
              spellcheck={false}
              onInput={(e) => setTrig({ name: (e.target as HTMLInputElement).value })}
            />
          </>
        );
      case "files":
        return (
          <>
            <input
              class="sch-trig-folder"
              value={t.folder}
              aria-label="The folder to watch"
              placeholder={watched[0] ?? "~/inbox"}
              list="sch-watch-folders"
              spellcheck={false}
              onInput={(e) => setTrig({ folder: (e.target as HTMLInputElement).value })}
            />
            <datalist id="sch-watch-folders">
              {watched.map((f) => <option key={f} value={f} />)}
            </datalist>
            <span class="sch-at">files named</span>
            <input
              class="sch-trig-pattern"
              value={t.pattern}
              aria-label="File names to watch, like *.pdf (empty: any file)"
              placeholder="any (or *.pdf)"
              spellcheck={false}
              onInput={(e) => setTrig({ pattern: (e.target as HTMLInputElement).value })}
            />
            <span class="sch-at">after</span>
            {num("sch-trig-quiet", t.quiet, "Minutes of quiet after the last change", (quiet) => setTrig({ quiet }))}
            <span class="sch-at">min of quiet</span>
            <label class="toggle sch-trig-sub">
              <input
                type="checkbox"
                checked={t.subfolders}
                onChange={(e) => setTrig({ subfolders: (e.target as HTMLInputElement).checked })}
              />
              <span class="toggle-track">
                <span class="toggle-thumb" />
              </span>
              <span>
                and subfolders <span class="sch-trig-sub-limit">(up to {FILES_DEPTH} levels down)</span>
              </span>
            </label>
          </>
        );
    }
  })();
  const triggerHint: Record<TriggerKind, string> = {
    note: "Fires only on notes where you switched on Allow triggers. Edits by its own agent, or by any scheduled or " +
      "triggered work, never fire it, so it can't loop.",
    git: "Muster reads the branch every 15 seconds (no hooks are installed). The new commits' subjects are passed on as data.",
    pr_opened: "Polled with your own gh login; nothing from GitHub reaches Muster. The first check only notes what is open.",
    ci_failed: "Polled with your own gh login; nothing from GitHub reaches Muster. The first check only notes past failures.",
    url: "This computer only, with a secret: after saving, copy the ready-made command from the schedule's menu. " +
      "Data sent with it is handed to the agent as untrusted text.",
    files: "Only inside folders you chose under Scheduling settings → Watched folders. Muster lists the folder every " +
      `15 seconds (at most 5000 entries${d.trig.subfolders ? `, and subfolders only ${FILES_DEPTH} levels down` : ""}; hidden ` +
      "and partial files are skipped, links aren't followed). Changes made while its agent, or any scheduled or " +
      "triggered work, is working count as an agent's own and don't fire it.",
  };
  const watchedNote = event && d.trig.kind === "note" && "when" in w && w.when.kind === "note" ? w.when.note_id : null;
  const stepAgents = choices.filter((c) => c.group !== "off");
  const stepAgentSelect = (value: string, label: string, onChange: (v: string) => void, none?: string) => (
    <span class="select-wrap">
      <select aria-label={label} value={value} onChange={(e) => onChange(e.currentTarget.value)}>
        {none !== undefined ? <option value="">{none}</option> : !value && <option value="">Pick an agent</option>}
        {stepAgents.map((c) => <option key={c.agent.id} value={c.agent.name}>{c.agent.name} ({KIND_LABEL[c.agent.kind]})</option>)}
      </select>
      <IconChevronDown size={14} />
    </span>
  );

  const missedOptions = [
    { v: "auto" as const, label: "Automatic", short: "Automatic" },
    { v: "run_once" as const, label: "Run once when Muster is back", short: "Run once" },
    { v: "skip" as const, label: "Skip", short: "Skip" },
  ];
  const missedHint = d.missed === "auto"
    ? `Automatic: ${missedAutoText(preview?.missed_default)}`
    : d.missed === "run_once"
    ? "The newest missed run happens once, shortly after Muster is back."
    : "Missed runs are recorded as skipped; it waits for its next time.";
  const conversationHint = d.conversation === "fresh"
    ? "Starts a new conversation each run, never while you're in a turn with it."
    : "Each run joins the agent's current conversation.";
  const notifyHint = d.notify === "on_failure"
    ? "A notice and a desktop notification when a run is blocked, refused or gets no reply."
    : d.notify === "always"
    ? "A notice and a desktop notification after every run."
    : "No notices; the history still shows every run.";
  const moreSummary = [
    (d.start || d.end) && "Date limits",
    d.maxRuns && `${d.maxRuns} runs`,
    phase2 && (d.then.okAgent
      ? `Then ask ${d.then.okAgent}`
      : d.then.failMode === "ask"
      ? "On failure, ask an agent"
      : d.then.failMode === "notify"
      ? "On failure, notify me"
      : "No follow-up"),
    capSummary(cap, event, editing),
    zone,
  ].filter(Boolean).join(" · ");

  return (
    <Modal class="dialog dialog-scroll dlg-calm sch-dlg" label={sched ? `Edit schedule ${sched.name}` : "New schedule"}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            save();
          }
        }}
      >
        <div class="dlg-head">
          <h2>{sched ? sched.name : "New schedule"}</h2>
          <span class={sched ? "muted" : "sr-only"}>
            {proposal
              ? `${sched!.made_by && sched!.made_by.approved_at === null ? `Proposed by ${sched!.made_by.agent}` : heldHeadline(sched!)}: saving keeps it waiting; it runs only once you approve it.`
              : sched
              ? sched.reading
              : event
              ? "A message Muster sends an agent when something happens, marked as triggered."
              : "A message Muster sends an agent on a timer, as if from you but marked as scheduled."}
          </span>
        </div>
        <div class="dlg-body">
          {!editing && eligible.length === 0
            ? agentField
            : (
              <div class="kind-row">
                {agentField}
                <input
                  class="pill pill-input sch-name-input"
                  value={d.name}
                  placeholder="Name (optional)"
                  aria-label="Name (optional)"
                  data-tip="Blank: the prompt's first line"
                  spellcheck={false}
                  onInput={(e) => set({ name: (e.target as HTMLInputElement).value })}
                />
              </div>
            )}
          {offHint && <span class="sr-only" id={`${uid}-agent`}>{offHint}</span>}
          {wantedOff && (
            <span class="field-hint field-bad">
              {wanted} doesn't take {work} work: tick {tick} in its Edit agent first.
            </span>
          )}
          {subClaude && (
            <div class="sch-claude-warn" role="note">
              <span class="perm-warn agent-warn">
                <IconShieldAlert size={13} /> {UNATTENDED_WARNING}
              </span>
              <span class="field-hint">
                Its recurring schedules stop after 7 days unless you renew them, and quiet hours are on by default.
              </span>
            </div>
          )}
          <div class="persona-field">
            <textarea
              ref={promptRef}
              class="quiet-input sch-prompt"
              rows={4}
              value={d.prompt}
              aria-label="Prompt"
              aria-describedby={`${uid}-prompt`}
              placeholder="Prompt, e.g. Summarise the pull requests opened since {last_run} and post it to your channel."
              onInput={(e) => set({ prompt: (e.target as HTMLTextAreaElement).value })}
            />
            <span class="field-hint sch-hint-wrap persona-hint" id={`${uid}-prompt`}>
              <span>
                Filled in each run: <code>{"{date}"}</code> the run's date, <code>{"{last_run}"}</code>{" "}
                when it last ran, <code>{"{last_reply}"}</code> the newest reply.
                {event && (
                  <>
                    {" "}
                    <code>{"{event}"}</code> what happened{d.trig.kind === "url" && (
                      <>
                        , <code>{"{payload}"}</code> the data sent with it
                      </>
                    )}, quoted as data (added at the end when the prompt doesn't use it).
                  </>
                )}
              </span>
            </span>
          </div>
          <div class="field">
            <div class="inline-field">
              {phase2
                ? (
                  <Seg
                    label="When"
                    value={d.mode}
                    options={[{ v: "time", label: "At a time" }, { v: "event", label: "When something happens" }]}
                    onChange={(mode) => set({ mode, quiet: null })}
                  />
                )
                : <span class="field-label" id="sch-when-label">When</span>}
            </div>
            {event
              ? (
                <div class="sch-when sch-trig" role="group" aria-label="What happens">
                  <span class="select-wrap sch-preset">
                    <select
                      aria-label="Event"
                      class="sch-trig-kind"
                      value={d.trig.kind}
                      onChange={(e) => setTrig({ kind: e.currentTarget.value as TriggerKind })}
                    >
                      {TRIGGER_KINDS.filter((k) => k.id !== "files" || phase3 || d.trig.kind === "files").map((k) => (
                        <option key={k.id} value={k.id}>{k.label}</option>
                      ))}
                    </select>
                    <IconChevronDown size={14} />
                  </span>
                  {triggerInputs}
                </div>
              )
              : (
                <div class="sch-when" role="group" aria-label="Timing" aria-labelledby={phase2 ? undefined : "sch-when-label"}>
                  <span class="select-wrap sch-preset">
                    <select
                      aria-label="Timing"
                      value={d.when.preset}
                      onChange={(e) => setWhen({ preset: e.currentTarget.value as WhenDraft["preset"] })}
                    >
                      {PRESETS.map((p) => <option key={p.id} value={p.id}>{p.label}</option>)}
                    </select>
                    <IconChevronDown size={14} />
                  </span>
                  {whenInputs}
                </div>
              )}
            <div class="sch-preview" aria-live="polite">
              {"error" in w
                ? <span class="field-bad">{w.error}</span>
                : pErr
                ? <span class="field-bad sch-preview-err">{pErr}</span>
                : preview && event
                ? (
                  <>
                    <span class="sch-reading">{preview.reading}</span>
                    {preview.note_triggers_off && watchedNote !== null && (
                      <span class="sch-trig-off">
                        Triggers are off for this note, so it won't fire yet.{" "}
                        <button
                          type="button"
                          class="sch-link"
                          onClick={() => {
                            A.setNoteTriggers(watchedNote, true);
                            setTimeout(() => setPAgain((n) => n + 1), 300);
                          }}
                        >
                          Allow triggers on it
                        </button>
                      </span>
                    )}
                    {preview.expires && !preview.expiry_warning && <span class="sch-expiry-note">Stops after 7 days unless you renew it.</span>}
                  </>
                )
                : preview
                ? (
                  <>
                    <span class="sch-reading">{preview.reading}</span>
                    {/* A one-off's reading already says when; only quiet hours are worth a line. */}
                    <span class="sch-next-runs" hidden={w.when.kind === "once" && preview.next.length > 0 && !preview.quiet[0]}>
                      {preview.next.length === 0 ? "No run coming up." : zone === browserZone() ? "Next: " : "Next here: "}
                      {preview.next.map((t, i) => (
                        <span key={t} class={cx("sch-next-run", preview.quiet[i] && "quiet")}>
                          {longWhen(t)}
                          {preview.quiet[i] && <span class="sch-quiet"> (quiet hours: skipped)</span>}
                          {i < preview.next.length - 1 && <span class="sch-sep"> · </span>}
                        </span>
                      ))}
                    </span>
                    {preview.expires && !preview.expiry_warning && (
                      <span class="sch-expiry-note">Stops after 7 days unless you renew it.</span>
                    )}
                  </>
                )
                : <span class="muted">{pBusy ? <Spinner size={10} /> : null} Reading it…</span>}
              {preview?.expiry_warning && <span class="field-bad sch-expiry-warning">{preview.expiry_warning}</span>}
            </div>
          </div>
          {noWatched
            ? (
              <div class="sch-none sch-trig-none" role="note">
                <p>
                  File triggers are off until you choose the folders they may watch, so none can use your agents'
                  time without you deciding where.
                </p>
                {/* Back here afterwards, with everything typed so far. */}
                <button
                  type="button"
                  class="btn btn-sm"
                  onClick={() => A.scheduleSettingsDialog({ kind: "schedule", id, agent: wanted, draft: { d, initial, more } })}
                >
                  Scheduling settings…
                </button>
              </div>
            )
            : event && <span class="field-hint sch-trig-hint">{triggerHint[d.trig.kind]}</span>}
          <div class="pills" role="group" aria-label="Run settings">
            {!event && (
              <PillSelect
                k="If missed"
                label="If missed (Muster was off or asleep)"
                value={d.missed}
                tip={missedHint}
                describedBy={`${uid}-missed`}
                onChange={(v) => set({ missed: v as Schedule["missed"] })}
                options={missedOptions.map((o) => ({ value: o.v, label: o.label, short: o.short }))}
              />
            )}
            <PillSelect
              k="Conversation"
              label="Conversation"
              value={d.conversation}
              tip={conversationHint}
              describedBy={`${uid}-conv`}
              onChange={(v) => set({ conversation: v as Schedule["conversation"] })}
              options={[{ value: "continue", label: "Continue" }, { value: "fresh", label: "Fresh each run" }]}
            />
            <PillSelect
              k="Notify me"
              label="Notify me"
              value={d.notify}
              tip={notifyHint}
              describedBy={`${uid}-notify`}
              onChange={(v) => set({ notify: v as Schedule["notify"] })}
              options={[{ value: "on_failure", label: "On failure" }, { value: "always", label: "Always" }, {
                value: "never",
                label: "Never",
              }]}
            />
            <label class={cx("check chip", d.noteOn && "on")} data-tip="Add each reply to a note, under a heading with its date">
              <input
                type="checkbox"
                class="sch-note-toggle"
                checked={d.noteOn}
                onChange={(e) => set({ noteOn: (e.target as HTMLInputElement).checked })}
              />
              Save replies to a note
            </label>
            <label
              class={cx("check chip", quietOn && "on")}
              data-tip={subClaude ? "On by default for Claude subscription agents" : "Set the hours in Scheduling settings"}
            >
              <input
                type="checkbox"
                class="sch-quiet-toggle"
                checked={quietOn}
                aria-describedby={subClaude ? `${uid}-quiet` : undefined}
                onChange={(e) => set({ quiet: (e.target as HTMLInputElement).checked })}
              />
              Skip quiet hours{quietHours && ` (${quietHours})`}
            </label>
          </div>
          {!event && <span class="sr-only" id={`${uid}-missed`}>{missedHint}</span>}
          <span class="sr-only" id={`${uid}-conv`}>{conversationHint}</span>
          <span class="sr-only" id={`${uid}-notify`}>{notifyHint}</span>
          {subClaude && <span class="sr-only" id={`${uid}-quiet`}>On by default for Claude subscription agents.</span>}
          {d.noteOn && (
            <div class="field pill-panel">
              <input
                class="sch-note"
                list="sch-note-titles"
                value={d.noteTitle}
                aria-label="Note title"
                placeholder="A note's title: pick one, or type a new one"
                spellcheck={false}
                onInput={(e) => set({ noteTitle: (e.target as HTMLInputElement).value })}
              />
              <datalist id="sch-note-titles">
                {[...notes.value.values()].map((n) => <option key={n.id} value={n.title} />)}
              </datalist>
              <span class={cx("field-hint", noteBad && "field-bad")}>
                {noteBad
                  ? "Name the note."
                  : note && "title" in note
                  ? `A new note named ${note.title} is made. Each reply is added under a heading with its date.`
                  : "Each reply is added to the end of the note under a heading with its date."}
              </span>
            </div>
          )}
          <MoreOptions open={more} onToggle={setMore} summary={moreSummary}>
            <div class="field">
              <div class="field-row sch-limits">
                <label class="field">
                  <span class="field-label">Start ({zone})</span>
                  <input class="sch-start" type="datetime-local" value={d.start}
                    onInput={(e) => set({ start: e.currentTarget.value })} />
                </label>
                <label class="field">
                  <span class="field-label">End ({zone})</span>
                  <input class="sch-end" type="datetime-local" value={d.end}
                    onInput={(e) => set({ end: e.currentTarget.value })} />
                </label>
                <label class="field">
                  <span class="field-label">Max runs</span>
                  <input class="sch-max-runs" inputMode="numeric" placeholder="No limit" value={d.maxRuns}
                    onInput={(e) => set({ maxRuns: e.currentTarget.value })} />
                </label>
              </div>
              <span class={cx("field-hint sch-limit-hint", limitHint && "field-bad")} aria-live="polite">
                {showCompleted && `${sched.runs_completed ?? 0} completed · `}
                {limitHint || "Optional · Runs must start before the end. Only delivered automatic runs count."}
              </span>
            </div>
            {phase2 && (
              <fieldset class="field sch-then">
                <legend class="field-label">Then…</legend>
                <div class="sch-then-row">
                  <span class="sch-at">When it replies, ask</span>
                  {stepAgentSelect(d.then.okAgent, "Agent to ask when it replies", (okAgent) => setThen({ okAgent }), "nobody")}
                </div>
                {d.then.okAgent && (
                  <textarea
                    class="sch-then-ok"
                    rows={2}
                    aria-label={`What to ask ${d.then.okAgent} when it replies`}
                    value={d.then.okPrompt}
                    placeholder="e.g. Here are the results: {reply} File a note with the likely causes."
                    onInput={(e) => setThen({ okPrompt: (e.target as HTMLTextAreaElement).value })}
                  />
                )}
                <Seg
                  label="When it fails (blocked, refused, no reply, an error)"
                  value={d.then.failMode}
                  options={[{ v: "none", label: "Nothing more" }, { v: "notify", label: "Notify me" }, {
                    v: "ask",
                    label: "Ask an agent",
                  }]}
                  onChange={(failMode) => setThen({ failMode })}
                />
                {d.then.failMode === "ask" && (
                  <>
                    <div class="sch-then-row">
                      <span class="sch-at">Ask</span>
                      {stepAgentSelect(d.then.failAgent, "Agent to ask when it fails", (failAgent) => setThen({ failAgent }))}
                    </div>
                    <textarea
                      class="sch-then-fail"
                      rows={2}
                      aria-label="What to ask when it fails"
                      value={d.then.failPrompt}
                      placeholder="e.g. The nightly check ended {outcome}. Look into why."
                      onInput={(e) => setThen({ failPrompt: (e.target as HTMLTextAreaElement).value })}
                    />
                  </>
                )}
                <span class={cx("field-hint", "sch-hint-wrap", "error" in steps && "field-bad")}>
                  <span>
                    {"error" in steps
                      ? steps.error
                      : d.then.failMode === "notify"
                      ? "A failure also sends you a notice and a desktop notification, whatever Notify me says."
                      : <><code>{"{reply}"}</code> quotes the reply as data, <code>{"{outcome}"}</code> says how it ended. Each step is one hop further down the same chain (messages stop after 8 hops).</>}
                  </span>
                </span>
                {nestedSteps(sched?.then) > 0 && (
                  <span class="field-hint sch-hint-wrap">
                    <span>
                      Its steps go {nestedSteps(sched?.then) + 1} levels deep (made with the API); the deeper ones stay as
                      they are while the step above them still asks an agent.
                    </span>
                  </span>
                )}
              </fieldset>
            )}
            <div class="field-row sch-more">
              <label class="field">
                <span class="field-label">At most this many runs a day</span>
                <input
                  class="sch-cap"
                  value={d.cap}
                  inputMode="numeric"
                  placeholder={event && !editing ? "10 (a trigger's default)" : "No cap"}
                  aria-invalid={"error" in cap}
                  onInput={(e) => set({ cap: (e.target as HTMLInputElement).value })}
                />
                <span class={cx("field-hint", "error" in cap && "field-bad")}>
                  {"error" in cap ? cap.error : event ? "Run now doesn't count. A note's triggers also stop at 10 runs a day together." : "Run now doesn't count."}
                </span>
              </label>
              <label class="field">
                <span class="field-label">Time zone</span>
                <input
                  class="sch-tz"
                  value={d.tz}
                  placeholder={browserZone() || "e.g. Europe/London"}
                  spellcheck={false}
                  onInput={(e) => set({ tz: (e.target as HTMLInputElement).value })}
                />
                <span class="field-hint">Times are read here, so 09:00 stays 09:00 when the clocks change.</span>
              </label>
            </div>
          </MoreOptions>
          {!more && "error" in steps && <span class="field-hint field-bad">{steps.error}</span>}
          {!more && "error" in cap && <span class="field-hint field-bad">{cap.error}</span>}
          {err && <div class="form-error">{err}</div>}
        </div>
        <div class="dlg-foot">
          <span class="muted dlg-foot-hint">
            <Kbd k="Ctrl+Enter" /> {sched ? "save" : "create"}
          </span>
          <button type="button" class="btn" onClick={close}>Cancel</button>
          <button type="submit" class="btn btn-primary" disabled={!canSave}>
            {busy ? <Spinner size={12} /> : null} {sched ? "Save" : "Create schedule"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

// ---------------- Scheduling settings ----------------

/** `back`: opened from the schedule dialog, which Cancel, Escape and Save return to. */
export function ScheduleSettingsDialog({ Modal, close, back = false }: { Modal: ModalT; close: () => void; back?: boolean }) {
  const [cur, setCur] = useState<ScheduleSettings | null>(scheduleSettings.value);
  const [paused, setPaused] = useState(cur?.paused ?? false);
  const [from, setFrom] = useState(cur?.quiet_start ?? "23:00");
  const [to, setTo] = useState(cur?.quiet_end ?? "07:00");
  const [capText, setCapText] = useState(String(cur?.unattended_cap ?? 24));
  const [spendText, setSpendText] = useState(cur?.spend ? String(cur.spend.cap) : "5");
  /** Per-agent caps as typed, by agent name (empty: none). */
  const [agentCaps, setAgentCaps] = useState<Record<string, string>>(() =>
    Object.fromEntries((cur?.spend?.agents ?? []).map((a) => [a.name, a.cap === null ? "" : String(a.cap)]))
  );
  /** Watched folders, one per line (Phase 3 backends). */
  const [foldersText, setFoldersText] = useState((cur?.watch_folders ?? []).join("\n"));
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const first = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => first.current?.focus(), []);
  useEffect(() => {
    // Always asked again: today's spend and the OpenRouter agents may have changed (the backend
    // also reads the key again when its reading is over a minute old, and says so with an event).
    rpc.call<ScheduleSettings>("schedule.settings.get").then((s) => {
      scheduleSettings.value = s;
      if (cur) {
        // Fields already showing stay as typed; agents new to the list get theirs.
        setCur(s);
        setAgentCaps((m) => ({
          ...Object.fromEntries((s.spend?.agents ?? []).map((a) => [a.name, a.cap === null ? "" : String(a.cap)])),
          ...m,
        }));
        return;
      }
      setCur(s);
      setPaused(s.paused);
      setFrom(s.quiet_start);
      setTo(s.quiet_end);
      setCapText(String(s.unattended_cap));
      setFoldersText((s.watch_folders ?? []).join("\n"));
      if (s.spend) {
        setSpendText(String(s.spend.cap));
        setAgentCaps(Object.fromEntries(s.spend.agents.map((a) => [a.name, a.cap === null ? "" : String(a.cap)])));
      }
    }).catch((e) => setErr(e instanceof Error ? e.message : String(e)));
  }, []);
  // The latest reading of today's spend (the settings event keeps it current).
  const spend = scheduleSettings.value?.spend ?? cur?.spend;
  const hhmm = (t: string) => /^([01]\d|2[0-3]):[0-5]\d$/.test(t.trim());
  const capN = /^\d+$/.test(capText.trim()) ? Number(capText.trim()) : NaN;
  const capOk = capN >= 1 && capN <= 200;
  const dollars = (t: string) => /^\$?\d+(\.\d{1,2})?$/.test(t.trim()) ? Number(t.trim().replace("$", "")) : NaN;
  const spendN = dollars(spendText);
  const spendOk = !spend || (spendN >= 0.01 && spendN <= 1000);
  const agentCapBad = Object.values(agentCaps).some((t) => t.trim() !== "" && !(dollars(t) >= 0.01 && dollars(t) <= 1000));
  const ok = !busy && hhmm(from) && hhmm(to) && capOk && spendOk && !agentCapBad;
  const save = async () => {
    if (!ok) return;
    const change: Record<string, unknown> = {};
    if (!cur || paused !== cur.paused) change.paused = paused;
    if (!cur || from.trim() !== cur.quiet_start) change.quiet_start = from.trim();
    if (!cur || to.trim() !== cur.quiet_end) change.quiet_end = to.trim();
    if (!cur || capN !== cur.unattended_cap) change.unattended_cap = capN;
    const folders = foldersText.split("\n").map((l) => l.trim()).filter(Boolean);
    if (cur?.watch_folders !== undefined && folders.join("\n") !== cur.watch_folders.join("\n")) change.watch_folders = folders;
    if (cur?.spend) {
      if (spendN !== cur.spend.cap) change.spend_cap = spendN;
      const caps: Record<string, number | null> = {};
      for (const a of cur.spend.agents) {
        const t = (agentCaps[a.name] ?? "").trim();
        const v = t === "" ? null : dollars(t);
        if (v !== a.cap) caps[a.name] = v;
      }
      if (Object.keys(caps).length) change.agent_spend_caps = caps;
    }
    if (!Object.keys(change).length) return close();
    setBusy(true);
    setErr(null);
    try {
      scheduleSettings.value = await rpc.call<ScheduleSettings>("schedule.settings.set", change);
      toast("success", "Scheduling settings saved.", 2500);
      close();
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <Modal class="dialog dialog-scroll dlg-calm sch-settings-dlg" label="Scheduling settings" onClose={close}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            save();
          }
        }}
      >
        <div class="dlg-head">
          <h2>Scheduling settings</h2>
          <span class="muted">For every schedule and every agent.</span>
        </div>
        <div class="dlg-body">
          <label class="toggle">
            <input
              ref={first}
              type="checkbox"
              class="sch-pause-all"
              checked={paused}
              onChange={(e) => setPaused((e.target as HTMLInputElement).checked)}
            />
            <span class="toggle-track">
              <span class="toggle-thumb" />
            </span>
            <span>
              Pause all schedules <span class="muted">(each one skips its runs until you resume)</span>
            </span>
          </label>
          <div class="field">
            <span class="field-label" id="sch-quiet-label">Quiet hours</span>
            <div class="sch-quiet-row" role="group" aria-labelledby="sch-quiet-label">
              <span class="sch-at">from</span>
              <input
                class="sch-time sch-quiet-from"
                value={from}
                aria-label="Quiet hours start"
                placeholder="23:00"
                inputMode="numeric"
                aria-invalid={!hhmm(from)}
                onInput={(e) => setFrom((e.target as HTMLInputElement).value)}
              />
              <span class="sch-at">to</span>
              <input
                class="sch-time sch-quiet-to"
                value={to}
                aria-label="Quiet hours end"
                placeholder="07:00"
                inputMode="numeric"
                aria-invalid={!hhmm(to)}
                onInput={(e) => setTo((e.target as HTMLInputElement).value)}
              />
            </div>
            <span class={cx("field-hint", "sch-hint-wrap", (!hhmm(from) || !hhmm(to)) && "field-bad")}>
              <span>
                {!hhmm(from) || !hhmm(to)
                  ? "Times as HH:MM, like 23:00."
                  : `Runs that fall in these hours are skipped, for schedules with quiet hours on: the default for Claude subscription agents. In this computer's time zone${
                    cur?.tz ? ` (${cur.tz})` : ""
                  }.`}
              </span>
            </span>
          </div>
          <label class="field">
            <span class="field-label">Unattended messages per agent per day</span>
            <input
              class="sch-unattended"
              value={capText}
              inputMode="numeric"
              aria-invalid={!capOk}
              onInput={(e) => setCapText((e.target as HTMLInputElement).value)}
            />
            <span class={cx("field-hint", "sch-hint-wrap", !capOk && "field-bad")}>
              <span>
                {capOk
                  ? "Counts scheduled and triggered messages, not yours, over any 24 hours. Past it, Muster refuses the message and says why. Default 24."
                  : "A number from 1 to 200."}
              </span>
            </span>
          </label>
          {cur?.watch_folders !== undefined && (
            <label class="field">
              <span class="field-label">Watched folders</span>
              <textarea
                class="sch-watch-folders"
                rows={3}
                value={foldersText}
                placeholder="None yet, so file triggers are off. For example: ~/inbox"
                spellcheck={false}
                onInput={(e) => setFoldersText((e.target as HTMLTextAreaElement).value)}
              />
              <span class="field-hint sch-hint-wrap">
                <span>
                  One folder per line. A file trigger may watch only these folders (or folders inside them); with none,
                  file triggers are off. Removing a folder stops the triggers that watch it.
                </span>
              </span>
            </label>
          )}
          {spend && (
            <div class="field sch-spend">
              <span class="field-label">OpenRouter spend</span>
              <div class="sch-spend-today" role="status">
                {!spend.key_present
                  ? (
                    <span class="muted">
                      No OpenRouter key on this backend, so spend can't be read: scheduled and triggered work on an
                      OpenRouter agent still running from before is refused.
                    </span>
                  )
                  : spend.today === null
                  ? <span class="muted">{spend.error ? "" : "Not read yet today: it is read while an OpenRouter agent works."}</span>
                  : (
                    <>
                      <span class={cx("sch-spend-num", spend.today >= spend.cap && "over")}>{money(spend.today)}</span>
                      <span class="muted"> today of {money(spend.cap)} · resets at 00:00 UTC (OpenRouter's day)</span>
                      {spend.checked_at && <span class="muted"> · read {idleText(Date.now() - spend.checked_at)} ago</span>}
                    </>
                  )}
                {spend.key_present && spend.error && (
                  <span class="sch-spend-err">The last reading failed: {spend.error}</span>
                )}
                {spend.key_present && (spend.checked_at === null || Date.now() - spend.checked_at > 15 * 60_000) && (
                  <span class="sch-spend-err">
                    {spend.checked_at === null ? "No reading yet" : "No reading in the last 15 minutes"}: scheduled and triggered
                    work on OpenRouter is refused until one succeeds (what you type still goes).
                  </span>
                )}
              </div>
              <label class="sch-spend-cap">
                <span>Daily cap for all OpenRouter agents, in dollars</span>
                <input
                  class="sch-spend-input"
                  value={spendText}
                  inputMode="decimal"
                  aria-invalid={!spendOk}
                  onInput={(e) => setSpendText((e.target as HTMLInputElement).value)}
                />
              </label>
              {spend.agents.length > 0 && (
                <div class="sch-spend-agents" role="group" aria-label="Per-agent caps">
                  {spend.agents.map((a) => (
                    <label key={a.id} class="sch-spend-agent">
                      <span class="sch-spend-name">{a.name}</span>
                      <span class="muted sch-spend-spent" data-tip="Estimated: what the key spent while this agent was working (shared evenly when several were)">~{money(a.spent)} today (estimated)</span>
                      <input
                        class="sch-spend-input"
                        value={agentCaps[a.name] ?? ""}
                        placeholder="no own cap"
                        inputMode="decimal"
                        aria-label={`Daily cap for ${a.name}, in dollars`}
                        onInput={(e) => setAgentCaps({ ...agentCaps, [a.name]: (e.target as HTMLInputElement).value })}
                      />
                    </label>
                  ))}
                </div>
              )}
              <span class={cx("field-hint", "sch-hint-wrap", (!spendOk || agentCapBad) && "field-bad")}>
                <span>
                  {!spendOk || agentCapBad
                    ? "Dollars from 0.01 to 1000 (the overall cap is always on)."
                    : "At a cap, scheduled and triggered messages to OpenRouter agents are refused (\"budget\") with one alert; a run already going finishes, and what you type always goes. Read from OpenRouter's own count for the key."}
                </span>
              </span>
            </div>
          )}
          {err && <div class="form-error">{err}</div>}
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" onClick={close}>{back ? "Back to the schedule" : "Cancel"}</button>
          <button type="submit" class="btn btn-primary" disabled={!ok}>
            {busy ? <Spinner size={12} /> : null} Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
