import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { rpc } from "../rpc.ts";
import type { UsageHistory, UsageSeries } from "../types.ts";
import { type AccountBars, formatAge, formatReset, isHidden, setHidden, windowName } from "../account_profiles.ts";
import { prefs, setPref } from "../state.ts";
import { usageAccounts } from "./AccountProfiles.tsx";
import {
  type HistoryAccount,
  historyAccounts,
  lineRuns,
  withLiveAccounts,
  projection,
  spreadLabels,
  timeTicks,
  valueAt,
  windowNow,
} from "../usage_history.ts";
import { cx } from "../util.ts";

type ModalT = (p: { children: ComponentChildren; class?: string; label: string }) => ComponentChildren;

const DAY = 86_400_000;
const RANGES = [
  { ms: DAY, label: "1 day" },
  { ms: 7 * DAY, label: "7 days" },
  { ms: 30 * DAY, label: "30 days" },
];
/** A figure older than this is shown as not current (the backend's `stale_after_ms`). */
const STALE_MS = 30 * 60_000;
/** Series colours: fixed slots (styles.css `--uh-1`…`--uh-8`), by the account's place in the
 * full list, so hiding one or switching windows never repaints the others. */
const SLOTS = 8;
const H = 260;
const PAD = { l: 38, r: 14, t: 12, b: 24 };

const pct = (v: number) => `${Math.round(v)}%`;
const when = (ms: number) =>
  new Date(ms).toLocaleString([], { weekday: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false });

/** The sidebar Usage card's Details window: every account's usage over time as a chart, and a
 * compact table of where each stands now, with which accounts the sidebar shows. */
export function UsageHistoryDialog({ Modal, close }: { Modal: ModalT; close: () => void }) {
  const [range, setRange] = useState(7 * DAY);
  const [win, setWin] = useState(10080);
  const [data, setData] = useState<UsageHistory | null>(null);
  const [error, setError] = useState("");
  const [hidden, setHidden] = useState<Set<string>>(new Set());

  useEffect(() => {
    let alive = true;
    const load = () =>
      rpc.call<UsageHistory>("usage_history.get", { since: Date.now() - range })
        .then((h) => {
          if (!alive) return;
          setData(h);
          setError("");
        })
        .catch((e) => alive && setError(e instanceof Error ? e.message : String(e)));
    load();
    const poll = setInterval(load, 60_000);
    return () => {
      alive = false;
      clearInterval(poll);
    };
  }, [range]);

  // The sidebar's accounts (kept current by its Usage card), hidden ones too, so one without
  // readings yet still shows; then any that only have history.
  const sidebar = usageAccounts(Date.now());
  const live = sidebar.map((a) => ({ key: a.key, tool: a.tool, name: a.full ?? a.name }));
  const liveKeys = live.map((a) => `${a.key}\u0000${a.name}`).join("\u0001");
  const accounts = useMemo(() => withLiveAccounts(historyAccounts(data?.series ?? []), live), [data, liveKeys]);
  const windows = [...new Set((data?.series ?? []).map((s) => s.window_minutes))].sort((a, b) => a - b);
  const shownWin = windows.includes(win) ? win : windows[windows.length - 1] ?? win;
  const slot = (key: string) => (accounts.findIndex((a) => a.key === key) % SLOTS) + 1;
  const now = data?.now ?? Date.now();

  return (
    <Modal class="dialog dialog-scroll dlg-calm uh-dialog" label="Usage details">
      <div class="dlg-head">
        <h2>Usage details</h2>
      </div>
      <div class="dlg-body">
        <div class="uh-controls">
          {windows.length > 1 && (
            <div class="seg" role="radiogroup" aria-label="Window">
              {windows.map((m) => (
                <button
                  key={m}
                  type="button"
                  role="radio"
                  aria-checked={shownWin === m}
                  class={cx("seg-btn", shownWin === m && "on")}
                  onClick={() => setWin(m)}
                >
                  {windowName(m).title}
                </button>
              ))}
            </div>
          )}
          <div class="seg" role="radiogroup" aria-label="Time range">
            {RANGES.map((r) => (
              <button
                key={r.ms}
                type="button"
                role="radio"
                aria-checked={range === r.ms}
                class={cx("seg-btn", range === r.ms && "on")}
                onClick={() => setRange(r.ms)}
              >
                {r.label}
              </button>
            ))}
          </div>
        </div>
        {error
          ? <p class="field-hint field-bad" role="alert">Couldn't read the usage history: {error}</p>
          : !data
          ? <p class="field-hint">Loading…</p>
          : !accounts.length
          ? (
            <p class="field-hint">
              No readings yet. Muster records them from now on, as Claude, Codex and Antigravity sessions report
              their usage.
            </p>
          )
          : (
            <>
              <Chart
                series={data.series.filter((s) => s.window_minutes === shownWin && !hidden.has(s.key))}
                slot={slot}
                since={data.since}
                now={now}
                range={range}
              />
              <HistoryTable
                accounts={accounts}
                win={shownWin}
                now={now}
                slot={slot}
                hidden={hidden}
                sidebar={sidebar}
                onToggle={(key) =>
                  setHidden((h) => {
                    const next = new Set(h);
                    if (!next.delete(key)) next.add(key);
                    return next;
                  })}
              />
            </>
          )}
        <p class="field-hint">
          Each line holds a reading until the next one. Dashed: no reading for over an hour. The thin dashed line
          after now is the pace so far in that window, carried to its reset. Readings are kept 35 days. Untick
          Sidebar to keep an account out of the sidebar's Usage list.
        </p>
      </div>
      <div class="dlg-foot">
        <button class="btn" type="button" onClick={close}>Done</button>
      </div>
    </Modal>
  );
}

function Chart({ series, slot, since, now, range }: {
  series: UsageSeries[];
  slot: (key: string) => number;
  since: number;
  now: number;
  range: number;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(680);
  const [hover, setHover] = useState<number | null>(null);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const measure = () => setW(Math.max(320, el.clientWidth));
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  // A fifth of the range after now, for where each window is heading.
  const t0 = since;
  const t1 = now + range / 5;
  const x = (t: number) => PAD.l + ((t - t0) / (t1 - t0)) * (w - PAD.l - PAD.r);
  const y = (v: number) => PAD.t + (1 - Math.min(100, Math.max(0, v)) / 100) * (H - PAD.t - PAD.b);
  const path = (pts: [number, number][]) => pts.map(([t, v], i) => `${i ? "L" : "M"}${x(t).toFixed(1)},${y(v).toFixed(1)}`).join("");
  const clip = useMemo(() => `uh-clip-${Math.random().toString(36).slice(2)}`, []);
  const ticks = timeTicks(t0, t1);
  // The figure at now, labelled beside the now line, pushed apart so none overlaps.
  const nowFigures = series.map((s) => ({ s, v: windowNow(s, now, Infinity).used }))
    .filter((f): f is { s: UsageSeries; v: number } => f.v != null);
  const labelY = spreadLabels(nowFigures.map((f) => y(f.v) - 4), 12, PAD.t + 8, H - PAD.b - 2);
  const hoverT = hover != null && hover >= t0 && hover <= now ? hover : null;
  const story = series.map((s) => {
    const v = windowNow(s, now, Infinity).used;
    return `${s.name} ${v == null ? "unknown" : pct(v)}`;
  }).join(", ");

  return (
    <div class="uh-chart" ref={box}>
      <svg
        width={w}
        height={H}
        role="img"
        aria-label={`Usage over time. Now: ${story || "no figures"}. The table below has the figures.`}
        onPointerMove={(e) => {
          const r = (e.currentTarget as SVGSVGElement).getBoundingClientRect();
          const px = e.clientX - r.left;
          setHover(t0 + ((px - PAD.l) / (w - PAD.l - PAD.r)) * (t1 - t0));
        }}
        onPointerLeave={() => setHover(null)}
      >
        <defs>
          <clipPath id={clip}>
            <rect x={PAD.l} y={0} width={w - PAD.l - PAD.r} height={H} />
          </clipPath>
        </defs>
        <rect class="uh-future" x={x(now)} y={PAD.t} width={Math.max(0, x(t1) - x(now))} height={H - PAD.t - PAD.b} />
        {[0, 25, 50, 75, 100].map((v) => (
          <g key={v}>
            <line class="uh-grid" x1={PAD.l} x2={w - PAD.r} y1={y(v)} y2={y(v)} />
            <text class="uh-axis" x={PAD.l - 6} y={y(v) + 3.5} text-anchor="end">{v}%</text>
          </g>
        ))}
        {ticks.map((tk) => (
          <text key={tk.t} class="uh-axis" x={x(tk.t)} y={H - 7} text-anchor="middle">{tk.label}</text>
        ))}
        <g clip-path={`url(#${clip})`}>
          {series.map((s) => {
            const c = `var(--uh-${slot(s.key)})`;
            const p = projection(s, now);
            const dots = s.points.filter((pt) => pt.at >= t0);
            return (
              <g key={s.key} style={{ color: c }}>
                {lineRuns(s.points, now).map((r, i) => (
                  <path key={i} class={cx("uh-line", r.kind === "gap" && "uh-gap")} d={path(r.pts)} />
                ))}
                {dots.length <= 160 && dots.map((pt) => (
                  <rect key={pt.at} class="uh-dot" x={x(pt.at) - 2} y={y(pt.used) - 2} width={4} height={4} />
                ))}
                {p && <path class="uh-proj" d={path([p.from, p.to])} />}
              </g>
            );
          })}
        </g>
        <line class="uh-now" x1={x(now)} x2={x(now)} y1={PAD.t} y2={H - PAD.b} />
        <text class="uh-axis uh-now-label" x={x(now) + 4} y={H - PAD.b - 4}>now</text>
        {nowFigures.map((f, i) => (
          <text key={f.s.key} class="uh-figure" x={x(now) - 5} y={labelY[i]} text-anchor="end">{pct(f.v)}</text>
        ))}
        {hoverT != null && (
          <line class="uh-cross" x1={x(hoverT)} x2={x(hoverT)} y1={PAD.t} y2={H - PAD.b} />
        )}
      </svg>
      {hoverT != null && (
        <div
          class={cx("uh-tip", x(hoverT) > w * 0.6 && "uh-tip-left")}
          style={{ left: `${x(hoverT)}px` }}
          aria-hidden="true"
        >
          <div class="uh-tip-time">{when(hoverT)}</div>
          {series.map((s) => {
            const v = valueAt(s.points, hoverT);
            return (
              <div key={s.key} class="uh-tip-row">
                <span class="uh-swatch" style={{ background: `var(--uh-${slot(s.key)})` }} />
                <span class="uh-tip-name">{s.name}</span>
                <b>{v == null ? "–" : pct(v)}</b>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

/** Where each account stands now: both windows, the chosen window's pace to its reset, and
 * how old the newest reading is. A row's colour button hides or shows its line; its Sidebar
 * box, whether the sidebar's Usage list shows it (accounts the sidebar has, only). */
function HistoryTable({ accounts, win, now, slot, hidden, sidebar, onToggle }: {
  accounts: HistoryAccount[];
  win: number;
  now: number;
  slot: (key: string) => number;
  hidden: Set<string>;
  sidebar: AccountBars[];
  onToggle: (key: string) => void;
}) {
  const title = windowName(win).title;
  const left = prefs.value.usageHidden;
  return (
    <div class="usage-table-wrap">
      <table class="usage-table uh-table">
        <thead>
          <tr>
            <th scope="col">Account</th>
            <th scope="col">5-hour</th>
            <th scope="col">Weekly</th>
            <th scope="col">{title} pace</th>
            <th scope="col">Last reading</th>
            <th scope="col" class="uh-side">Sidebar</th>
          </tr>
        </thead>
        <tbody>
          {accounts.map((a) => {
            const latest = Math.max(0, ...[...a.windows.values()].map((s) => s.points[s.points.length - 1]?.at ?? 0));
            const chosen = a.windows.get(win);
            const p = chosen ? projection(chosen, now) : null;
            const off = hidden.has(a.key);
            const side = sidebar.find((s) => s.key === a.key);
            return (
              <tr key={a.key} class={cx(off && "usage-off")}>
                <th scope="row">
                  <button
                    type="button"
                    class="uh-toggle"
                    aria-pressed={!off}
                    title={off ? "Show its line" : "Hide its line"}
                    onClick={() => onToggle(a.key)}
                  >
                    <span class="uh-swatch" style={{ background: off ? "transparent" : `var(--uh-${slot(a.key)})`, borderColor: `var(--uh-${slot(a.key)})` }} />
                    <span class="usage-name">{a.name}</span>
                  </button>
                </th>
                <NowCell s={a.windows.get(300)} now={now} />
                <NowCell s={a.windows.get(10080)} now={now} />
                <td class="usage-cell">
                  {p
                    ? p.fullAt != null
                      ? (
                        <>
                          <span class="usage-main uh-full">100% by {formatReset(p.fullAt / 1000, now)}</span>
                          <span class="usage-detail">resets {formatReset(p.resetAt / 1000, now)}</span>
                        </>
                      )
                      : (
                        <>
                          <span class="usage-main">{pct(p.atReset)} at reset</span>
                          <span class="usage-detail">resets {formatReset(p.resetAt / 1000, now)}</span>
                        </>
                      )
                    : <span class="usage-detail">–</span>}
                </td>
                <td class="usage-seen">{latest ? formatAge(latest, now) : "none yet"}</td>
                <td class="uh-side">
                  {side && (
                    <input
                      type="checkbox"
                      checked={!isHidden(side, left)}
                      aria-label={`Show ${a.name} in the sidebar`}
                      title={isHidden(side, left) ? "Hidden from the sidebar" : "Shown in the sidebar"}
                      // The pref as it is now: another box may have changed it since this render.
                      onChange={(e) =>
                        setPref("usageHidden", setHidden(side, prefs.value.usageHidden, !e.currentTarget.checked))}
                    />
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

function NowCell({ s, now }: { s: UsageSeries | undefined; now: number }) {
  const n = windowNow(s, now, STALE_MS);
  if (!s || n.at == null) return <td class="usage-cell usage-uncertain"><span class="usage-detail">–</span></td>;
  return (
    <td class={cx("usage-cell", (n.stale || n.reset) && "usage-uncertain", n.used != null && n.used >= 90 && !n.stale && "usage-high")}>
      <span class="usage-main">{n.used == null ? "–" : pct(n.used)}</span>
      <span class="usage-detail">
        {n.reset
          ? `reset ${formatReset(n.resetAt! / 1000, now)}`
          : n.resetAt != null
          ? `resets ${formatReset(n.resetAt / 1000, now)}`
          : n.used === 0
          ? "no window running"
          : "reset time unknown"}
      </span>
    </td>
  );
}
