// The Blocked log (docs/UI.md "Blocked log"): what guards, card-writer and Muster's messaging limits
// stopped, newest first, and the button in the Needs you rail's header that opens it.
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import * as A from "../actions.ts";
import { blocked } from "../blocked.ts";
import {
  BLOCKED_MAX, emptyText, endLabel, factsOf, isOpen, KIND_FILTERS, kindLabel, targetLabel, whenLabel, whoLabel,
} from "../blocked_model.ts";
import { fullTime } from "../ended.ts";
import { IconShieldAlert, IconX } from "../icons.tsx";
import { meta } from "../state.ts";
import type { BlockedEvent } from "../types.ts";
import { cx, tildify } from "../util.ts";
import { Spinner } from "./common.tsx";

type ModalT = (p: { children: ComponentChildren; class?: string; label: string }) => ComponentChildren;

/** Opens the log. It has a count only while something is open. */
export function BlockedButton() {
  if (!blocked.supported.value) return null;
  const n = blocked.openCount.value;
  return (
    <button
      type="button"
      class={cx("bl-btn", n > 0 && "on")}
      aria-label={n > 0 ? `Blocked log, ${n} open` : "Blocked log"}
      data-tip={n > 0 ? `Blocked log: ${n} open` : "Blocked log"}
      onClick={A.openBlockedLog}
    >
      <IconShieldAlert size={14} />
      {n > 0 && <span class="bl-count">{n > 99 ? "99+" : n}</span>}
    </button>
  );
}

export function BlockedLogDialog({ Modal, close }: { Modal: ModalT; close: () => void }) {
  const kind = blocked.kind.value, all = blocked.all.value, revision = blocked.revision.value;
  const rows = blocked.rows.value, open = blocked.openCount.value;
  const [now, setNow] = useState(Date.now);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setNow(Date.now());
    blocked.load();
  }, [kind, all, revision]);
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);

  /** Dismiss `id`. Its button goes: keyboard focus moves to the next row's, else the list. */
  const dismiss = (id: number, button: HTMLElement) => {
    const buttons = [...list.current?.querySelectorAll<HTMLElement>(".bl-dismiss") ?? []];
    const i = buttons.indexOf(button);
    (buttons[i + 1] ?? buttons[i - 1] ?? list.current)?.focus({ preventScroll: true });
    blocked.dismiss(id);
  };
  const shown = rows.filter(isOpen).length;
  const empty = emptyText(kind, all);
  const error = blocked.loadError.value ? `Couldn't load the log: ${blocked.loadError.value}` : null;
  const refused = blocked.dismissError.value ? `Couldn't dismiss: ${blocked.dismissError.value}` : null;
  return (
    <Modal class="dialog dialog-scroll dlg-calm bl-dialog" label="Blocked log">
      <div class="dlg-head bl-head">
        <h2>Blocked log</h2>
        <span class="muted" role="status">{open === 0 ? "Nothing open" : `${open} open`}</span>
        <button type="button" class="rh-btn bl-close" aria-label="Close" data-tip="Close" data-keys="Esc" onClick={close}>
          <IconX size={14} />
        </button>
      </div>
      <div class="bl-controls">
        <div class="seg" role="group" aria-label="Kind">
          {KIND_FILTERS.map((f) => (
            <button
              type="button"
              key={f.kind}
              data-kind={f.kind}
              class={cx("seg-btn", kind === f.kind && "on")}
              aria-pressed={kind === f.kind}
              onClick={() => blocked.kind.value = f.kind}
            >
              {f.label}
            </button>
          ))}
        </div>
        <div class="seg" role="group" aria-label="Status">
          {[false, true].map((v) => (
            <button
              type="button"
              key={String(v)}
              data-show={v ? "all" : "open"}
              class={cx("seg-btn", all === v && "on")}
              aria-pressed={all === v}
              onClick={() => blocked.all.value = v}
            >
              {v ? "All" : "Open"}
            </button>
          ))}
        </div>
        {shown > 1 && (
          <button type="button" class="btn btn-sm bl-dismiss-all" onClick={() => {
            list.current?.focus({ preventScroll: true });
            blocked.dismissShown();
          }}>
            Dismiss all {shown}
          </button>
        )}
      </div>
      {(error || refused) && <div class="form-error bl-error" role="alert">{error ?? refused}</div>}
      {/* A Tab stop of its own: without a Dismiss button in it, only this lets the keys scroll it. */}
      <div class="dlg-body bl-list" ref={list} tabIndex={0} role="region" aria-label="Blocked entries"
        aria-busy={blocked.loading.value && !error}>
        {rows.map((e) => <Row key={e.id} e={e} now={now} dismiss={dismiss} />)}
        {rows.length === 0 && !error && (blocked.loading.value
          ? <div class="bl-empty"><Spinner size={12} /></div>
          : (
            <div class="bl-empty">
              <b>{empty.title}</b>
              <span>{empty.note}</span>
            </div>
          ))}
        {blocked.cut.value && <div class="bl-cut">Showing the newest {BLOCKED_MAX}. Older entries are left out.</div>}
      </div>
    </Modal>
  );
}

function Row({ e, now, dismiss }: { e: BlockedEvent; now: number; dismiss: (id: number, button: HTMLElement) => void }) {
  const who = whoLabel(e), target = targetLabel(e), end = endLabel(e), times = e.repeats + 1;
  const facts = factsOf(e, (path) => tildify(path, meta.value.home));
  const ended = e.resolved_at ?? e.dismissed_at;
  return (
    <article class={cx("bl-row", end && "done")} data-id={e.id} data-kind={e.kind}>
      <div class="bl-top">
        <span class={`bl-kind ${e.kind}`}>{kindLabel(e.kind)}</span>
        <b class="bl-who">{who}</b>
        <span class="bl-what">
          <code>{e.tool}</code>
          {target && <><span class="bl-arrow" aria-label="for">→</span><span class="bl-target">{target}</span></>}
        </span>
        {times > 1 && <span class="bl-times" data-tip={`Stopped ${times} times`}>×{times}</span>}
        <time class="bl-time" dateTime={new Date(e.created_at).toISOString()} data-tip={fullTime(e.created_at)}>
          {whenLabel(e.created_at, now)}
        </time>
        {end ? <span class="bl-end" data-tip={ended ? fullTime(ended) : undefined}>{end}</span> : (
          <button
            type="button"
            class="btn btn-sm bl-dismiss"
            aria-label={`Dismiss ${kindLabel(e.kind)}: ${who}, ${e.tool}`}
            onClick={(ev) => dismiss(e.id, ev.currentTarget)}
          >
            Dismiss
          </button>
        )}
      </div>
      <p class="bl-reason">{e.reason}</p>
      {facts.length > 0 && <p class="bl-facts">{facts.map((f) => <span key={f}>{f}</span>)}</p>}
    </article>
  );
}
