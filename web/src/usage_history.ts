// Usage over time (`usage_history.get`, src/usage_history.rs): how the Usage history window
// turns readings into lines, projections and table cells. Pure, so it is tested without a DOM.

import type { UsagePoint, UsageSeries } from "./types.ts";

/** No reading for longer than this: the line across it is drawn dashed (Muster wasn't seeing
 * that account; it may have been used elsewhere). */
export const GAP_MS = 60 * 60_000;

/** A run of the line drawn one way: `seen` solid, `gap` dashed. Vertices are [time ms, %]. */
export interface Run {
  kind: "seen" | "gap";
  pts: [number, number][];
}

/** The account's figure as a step line from its first reading to `now`: each reading holds
 * until the next one; a window whose reset time passed drops to 0 there and stays at 0 until
 * the next reading. Long stretches without readings are `gap` runs. */
export function lineRuns(points: UsagePoint[], now: number): Run[] {
  const segs: { kind: Run["kind"]; a: [number, number]; b: [number, number] }[] = [];
  // `silent`: how long the reading being held went without a next one (a reset inside that
  // stretch never makes its halves look watched).
  const flat = (t0: number, t1: number, v: number, silent: number) => {
    if (t1 > t0) segs.push({ kind: silent > GAP_MS ? "gap" : "seen", a: [t0, v], b: [t1, v] });
  };
  const jump = (t: number, from: number, to: number) => {
    if (from !== to) segs.push({ kind: "seen", a: [t, from], b: [t, to] });
  };
  points.forEach((p, i) => {
    const next = points[i + 1];
    const end = Math.max(p.at, next ? next.at : now);
    const reset = p.resets_at != null ? p.resets_at * 1000 : null;
    const silent = end - p.at;
    // A reading that arrived after its own reset time no longer applies: 0 from then on.
    let v = reset != null && reset <= p.at ? 0 : p.used;
    let from = p.at;
    if (reset != null && reset > p.at && reset < end) {
      flat(from, reset, v, silent);
      jump(reset, v, 0);
      v = 0;
      from = reset;
    }
    flat(from, end, v, silent);
    if (next) jump(next.at, v, next.used);
  });
  const runs: Run[] = [];
  for (const s of segs) {
    const last = runs[runs.length - 1];
    const tail = last?.pts[last.pts.length - 1];
    if (last && last.kind === s.kind && tail[0] === s.a[0] && tail[1] === s.a[1]) last.pts.push(s.b);
    else runs.push({ kind: s.kind, pts: [s.a, s.b] });
  }
  return runs;
}

/** The figure at time `t` as the line draws it; null before the first reading. */
export function valueAt(points: UsagePoint[], t: number): number | null {
  let p: UsagePoint | undefined;
  for (const q of points) {
    if (q.at > t) break;
    p = q;
  }
  if (!p) return null;
  return p.resets_at != null && p.resets_at * 1000 <= t ? 0 : p.used;
}

/** Where the window is heading at its pace so far: from `now` at the newest figure to its reset
 * (or to 100%, if it gets there first). The pace is the window's average since it started (its
 * reset time minus its length), so a burst early in the window counts for less than it looks.
 * Null when the newest reading has no running window, its reset passed, or too little of the
 * window has gone by to tell (5%). */
export interface Projection {
  from: [number, number];
  to: [number, number];
  /** % at the reset time if the pace holds (may be over 100). */
  atReset: number;
  /** Unix ms it reaches 100%, when that comes before the reset. */
  fullAt: number | null;
  /** Unix ms of the reset. */
  resetAt: number;
}

export function projection(s: UsageSeries, now: number): Projection | null {
  const p = s.points[s.points.length - 1];
  if (!p || p.resets_at == null) return null;
  const resetAt = p.resets_at * 1000;
  const length = s.window_minutes * 60_000;
  const start = resetAt - length;
  const elapsed = p.at - start;
  if (resetAt <= now || elapsed < length * 0.05 || elapsed > length) return null;
  const rate = p.used / elapsed;
  const from: [number, number] = [now, p.used];
  const atReset = p.used + rate * (resetAt - now);
  if (atReset <= 100 || rate <= 0) return { from, to: [resetAt, atReset], atReset, fullAt: null, resetAt };
  const fullAt = p.used >= 100 ? now : now + (100 - p.used) / rate;
  return { from, to: [fullAt, 100], atReset, fullAt, resetAt };
}

/** One window's figure for the table: the newest reading, unless its reset passed (then the
 * new figure is unknown). `stale`: older than `staleAfterMs`. */
export interface WindowNow {
  used: number | null;
  /** Unix ms. */
  resetAt: number | null;
  /** Unix ms of the newest reading. */
  at: number | null;
  stale: boolean;
  reset: boolean;
}

export function windowNow(s: UsageSeries | undefined, now: number, staleAfterMs: number): WindowNow {
  const p = s?.points[s.points.length - 1];
  if (!p) return { used: null, resetAt: null, at: null, stale: false, reset: false };
  const resetAt = p.resets_at != null ? p.resets_at * 1000 : null;
  const reset = resetAt != null && resetAt <= now;
  return { used: reset ? null : p.used, resetAt, at: p.at, stale: now - p.at > staleAfterMs, reset };
}

/** One account (a sidebar row) with its windows. */
export interface HistoryAccount {
  key: string;
  tool: UsageSeries["tool"];
  name: string;
  windows: Map<number, UsageSeries>;
}

/** Series grouped by account, in the backend's order (the sidebar's). */
export function historyAccounts(series: UsageSeries[]): HistoryAccount[] {
  const out = new Map<string, HistoryAccount>();
  for (const s of series) {
    let a = out.get(s.key);
    if (!a) out.set(s.key, a = { key: s.key, tool: s.tool, name: s.name, windows: new Map() });
    a.windows.set(s.window_minutes, s);
  }
  return [...out.values()];
}

/** Every account the sidebar shows (`live`, its order first), each with its history if it has
 * any, then accounts that have only history. An account with no readings yet still gets a row. */
export function withLiveAccounts(history: HistoryAccount[], live: { key: string; tool: UsageSeries["tool"]; name: string }[]): HistoryAccount[] {
  const out = live.map((l) => history.find((h) => h.key === l.key) ?? { ...l, windows: new Map<number, UsageSeries>() });
  return [...out, ...history.filter((h) => !live.some((l) => l.key === h.key))];
}

/** Axis labels across [t0, t1]: every 3 hours within a day, every day within ~10 days,
 * every 5 days beyond. Local time. */
export function timeTicks(t0: number, t1: number): { t: number; label: string }[] {
  const span = t1 - t0;
  const out: { t: number; label: string }[] = [];
  const d = new Date(t0);
  if (span <= 36 * 3600_000) {
    d.setMinutes(0, 0, 0);
    d.setHours(Math.ceil(d.getHours() / 3) * 3);
    for (; d.getTime() <= t1; d.setHours(d.getHours() + 3)) {
      if (d.getTime() < t0) continue;
      out.push({ t: d.getTime(), label: `${String(d.getHours()).padStart(2, "0")}:00` });
    }
    return out;
  }
  const step = span <= 10 * 86_400_000 ? 1 : 5;
  d.setHours(0, 0, 0, 0);
  if (d.getTime() < t0) d.setDate(d.getDate() + 1);
  for (; d.getTime() <= t1; d.setDate(d.getDate() + step)) {
    out.push({
      t: d.getTime(),
      label: step === 1
        ? d.toLocaleDateString([], { weekday: "short", day: "numeric" })
        : d.toLocaleDateString([], { month: "short", day: "numeric" }),
    });
  }
  return out;
}

/** Push labels apart so none overlaps: each at least `gap` from the next, kept inside
 * [lo, hi]. Input and output in the same order. */
export function spreadLabels(ys: number[], gap: number, lo: number, hi: number): number[] {
  const order = ys.map((y, i) => ({ y, i })).sort((a, b) => a.y - b.y);
  for (let k = 1; k < order.length; k++) order[k].y = Math.max(order[k].y, order[k - 1].y + gap);
  const over = order.length ? order[order.length - 1].y - hi : 0;
  if (over > 0) for (const o of order) o.y -= over;
  for (let k = 0; k < order.length; k++) order[k].y = Math.max(order[k].y, k ? order[k - 1].y + gap : lo);
  const out = new Array<number>(ys.length);
  for (const o of order) out[o.i] = o.y;
  return out;
}
