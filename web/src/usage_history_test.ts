import {
  GAP_MS,
  historyAccounts,
  lineRuns,
  projection,
  spreadLabels,
  timeTicks,
  valueAt,
  windowNow,
  withLiveAccounts,
} from "./usage_history.ts";
import type { UsageSeries } from "./types.ts";

function equal(a: unknown, b: unknown) {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`Expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}

const M = 60_000;
const H = 60 * M;
const pt = (at: number, used: number, resets_at: number | null = null) => ({ at, used, resets_at });

Deno.test("the line steps from reading to reading and holds to now", () => {
  const runs = lineRuns([pt(0, 10), pt(10 * M, 20), pt(20 * M, 20)], 30 * M);
  equal(runs, [{ kind: "seen", pts: [[0, 10], [10 * M, 10], [10 * M, 20], [20 * M, 20], [30 * M, 20]] }]);
});

Deno.test("a reset drops the line to 0 at its time; a long silence is dashed", () => {
  // The 5-hour window resets at 2 h (Unix s); the next reading comes at 4 h.
  const runs = lineRuns([pt(0, 40, (2 * H) / 1000), pt(4 * H, 5)], 4 * H + 10 * M);
  equal(runs, [
    { kind: "gap", pts: [[0, 40], [2 * H, 40]] },
    { kind: "seen", pts: [[2 * H, 40], [2 * H, 0]] },
    { kind: "gap", pts: [[2 * H, 0], [4 * H, 0]] },
    { kind: "seen", pts: [[4 * H, 0], [4 * H, 5], [4 * H + 10 * M, 5]] },
  ]);
  equal(valueAt([pt(0, 40, (2 * H) / 1000)], H), 40);
  equal(valueAt([pt(0, 40, (2 * H) / 1000)], 2 * H), 0);
  equal(valueAt([pt(5, 40)], 0), null);
  // A reset inside a long silence: both halves dashed.
  equal(lineRuns([pt(0, 40, (45 * M) / 1000), pt(90 * M, 5)], 90 * M).map((r) => r.kind), ["gap", "seen", "gap", "seen"]);
  // A reading that came after its own reset time draws 0, as the table shows it unknown.
  equal(lineRuns([pt(30 * M, 52, 0)], H), [{ kind: "seen", pts: [[30 * M, 0], [H, 0]] }]);
  equal(valueAt([pt(30 * M, 52, 0)], 40 * M), 0);
  // Just under the gap is still solid.
  equal(lineRuns([pt(0, 1), pt(GAP_MS, 2)], GAP_MS)[0].kind, "seen");
});

const series = (window_minutes: number, points: ReturnType<typeof pt>[]): UsageSeries => ({
  key: "account-0", tool: "claude", name: "Work", window_minutes, points,
});

Deno.test("the projection follows the window's pace to its reset, or stops at 100%", () => {
  // Weekly window, 2 days in (reset in 5 days), 20% used: 10% a day, 70% at reset.
  const now = 10 * 24 * H;
  const reset = now + 5 * 24 * H;
  const slow = projection(series(10080, [pt(now, 20, reset / 1000)]), now)!;
  equal(Math.round(slow.atReset), 70);
  equal(slow.fullAt, null);
  equal(slow.to, [reset, slow.atReset]);
  // 60% in 2 days: 30% a day, full in 4/3 days, well before the reset.
  const fast = projection(series(10080, [pt(now, 60, reset / 1000)]), now)!;
  equal(fast.to[1], 100);
  equal(Math.round((fast.fullAt! - now) / H), 32);
  // Too early in the window, no running window, a passed reset: no projection.
  equal(projection(series(10080, [pt(now, 5, (now + 7 * 24 * H - H) / 1000)]), now), null);
  equal(projection(series(10080, [pt(now, 5, null)]), now), null);
  equal(projection(series(10080, [pt(now - H, 5, (now - 1) / 1000)]), now), null);
});

Deno.test("the table's figure: newest reading, unknown after its reset, stale when old", () => {
  const s = series(300, [pt(0, 30, (5 * H) / 1000)]);
  equal(windowNow(s, H, 30 * M), { used: 30, resetAt: 5 * H, at: 0, stale: true, reset: false });
  equal(windowNow(s, 6 * H, 30 * M).used, null);
  equal(windowNow(s, 6 * H, 30 * M).reset, true);
  equal(windowNow(undefined, 0, 30 * M).used, null);
});

Deno.test("series group into accounts in the backend's order", () => {
  const a = historyAccounts([
    series(300, []),
    series(10080, []),
    { key: "codex", tool: "codex", name: "Codex", window_minutes: 10080, points: [] },
  ]);
  equal(a.map((x) => [x.key, [...x.windows.keys()]]), [["account-0", [300, 10080]], ["codex", [10080]]]);
});

Deno.test("axis labels: hours within a day, days within a week", () => {
  const t0 = new Date(2026, 10, 30, 1, 30).getTime();
  const hours = timeTicks(t0, t0 + 12 * H).map((x) => x.label);
  equal(hours, ["03:00", "06:00", "09:00", "12:00"]);
  const days = timeTicks(t0, t0 + 7 * 24 * H);
  equal(days.length, 7);
  equal(new Date(days[0].t).getDate(), 1);
});

Deno.test("labels are pushed apart and kept inside the plot", () => {
  equal(spreadLabels([50, 52, 100], 12, 0, 200), [50, 62, 100]);
  equal(spreadLabels([195, 198], 12, 0, 200), [188, 200]);
});

Deno.test("every sidebar account gets a row, history or not, in the sidebar's order", () => {
  const h = historyAccounts([{ key: "codex", tool: "codex", name: "Codex", window_minutes: 10080, points: [] }, series(300, [])]);
  const all = withLiveAccounts(h, [
    { key: "account-0", tool: "claude", name: "Work" },
    { key: "antigravity:gemini", tool: "antigravity", name: "Antigravity Gemini models" },
  ]);
  equal(all.map((a) => [a.key, a.windows.size]), [["account-0", 1], ["antigravity:gemini", 0], ["codex", 1]]);
});
