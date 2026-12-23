import { defaultPrefs, readPrefs, toWire, type Viewer, ViewerSync } from "./viewer_prefs.ts";
import type { ViewerPrefs } from "./types.ts";

function equal(a: unknown, b: unknown, what = "") {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}\n got ${JSON.stringify(a)}\nwant ${JSON.stringify(b)}`);
}
const fresh = (over: Partial<Viewer> = {}): Viewer => ({ ...defaultPrefs, coldDismissed: [], dismissedUpdates: {}, ...over });

/** A daemon, and browsers with a localStorage each, the way state.ts joins them. */
class Daemon {
  viewer: ViewerPrefs = {};
  set(change: { viewer?: ViewerPrefs; seed_viewer?: ViewerPrefs }) {
    this.viewer = { ...change.seed_viewer, ...this.viewer, ...change.viewer };
  }
}
class Browser {
  sync: ViewerSync;
  constructor(public daemon: Daemon, public shows: Viewer) {
    this.sync = new ViewerSync(shows);
  }
  hello() {
    const seed = this.sync.seed(this.daemon.viewer, this.shows);
    this.heard();
    if (seed) this.daemon.set({ seed_viewer: seed });
    this.heard();
    this.send();
    return this;
  }
  heard() {
    this.shows = this.sync.heard(structuredClone(this.daemon.viewer), this.shows);
  }
  change(c: Partial<Viewer>) {
    this.shows = { ...this.shows, ...c };
  }
  send() {
    const change = this.sync.changes(this.shows);
    if (change) this.daemon.set({ viewer: change });
    this.heard();
    return change;
  }
}

Deno.test("a browser's earlier preferences go up once, and a new browser gets them", () => {
  const d = new Daemon();
  const desk = new Browser(d, fresh({ theme: "dark", fontSize: 16, hiddenRuns: { 9: 4, 12: -7 }, coldDismissed: ["3:100"] })).hello();
  equal(Object.keys(d.viewer).length, 15, "the whole set goes up, so no other browser fills in the rest");
  const laptop = new Browser(d, fresh()).hello();
  equal(laptop.shows, desk.shows);
  equal(laptop.send(), null, "it had only defaults to say");
  // An old browser with its own preferences comes back: the daemon's stay.
  const old = new Browser(d, fresh({ theme: "light", fontSize: 20 })).hello();
  equal([old.shows.theme, old.shows.fontSize, d.viewer.theme], ["dark", 16, "dark"]);
});

Deno.test("a new browser's defaults never go up, not even after it changes one setting", () => {
  const d = new Daemon();
  const laptop = new Browser(d, fresh()).hello();
  equal(d.viewer, {});
  laptop.change({ theme: "light" });
  equal(laptop.send(), { theme: "light" });
  // Reloaded: what it kept is what the daemon has, and defaults.
  new Browser(d, laptop.shows).hello();
  equal(d.viewer, { theme: "light" });
  // The desktop, with years of preferences, connects last: all but the theme are its own.
  new Browser(d, fresh({ theme: "dark", fontSize: 18, usageHidden: ["codex"] })).hello();
  equal([d.viewer.theme, d.viewer.font_size, d.viewer.usage_hidden], ["light", 18, ["codex"]]);
});

Deno.test("an unsent change survives a hello and other windows' changes; others' fields still arrive", () => {
  const d = new Daemon();
  d.set({ viewer: toWire(fresh()) as ViewerPrefs });
  const a = new Browser(d, fresh()).hello();
  const b = new Browser(d, fresh()).hello();
  a.change({ theme: "dark" });
  b.change({ fontSize: 20, theme: "light" });
  b.send();
  a.heard();
  equal([a.shows.theme, a.shows.fontSize], ["dark", 20]);
  equal(a.send(), { theme: "dark" });
  b.heard();
  equal(b.shows.theme, "dark");
  equal([a.send(), b.send()], [null, null], "both settled: no window answers the other's change");
});

Deno.test("key order in the daemon's answer isn't a change", () => {
  const d = new Daemon();
  const a = new Browser(d, fresh()).hello();
  a.change({ dismissedUpdates: { ui: "2", backend: "1" }, hiddenRuns: { 12: 1, 3: 2 } });
  a.send();
  d.viewer.dismissed_updates = { backend: "1", ui: "2" };
  a.heard();
  equal(a.send(), null);
});

Deno.test("an older backend and a refused change leave preferences in the browser", () => {
  const s = new ViewerSync(fresh());
  const mine = fresh({ theme: "dark" });
  equal(s.heard(undefined, mine), mine);
  equal([s.seed(undefined, mine), s.changes(mine)], [null, null]);
  equal(s.heard({}, mine), mine);
  const change = s.changes(mine)!;
  equal(change, { theme: "dark" });
  s.refused(change);
  equal(s.changes(mine), null, "not asked again");
});

Deno.test("only values the daemon takes are sent, and only ours are shown", () => {
  const long = "x".repeat(5000);
  const wire = toWire(fresh({
    fontSize: 40.6, recent: [long, ...Array(60).fill("s:1")], codexModel: "a\nb",
    hiddenRuns: { 1: 2, x: 3, 4: 1.5 } as Record<string, number>,
  }));
  equal([wire.font_size, wire.recent?.length, wire.codex_model, wire.hidden_runs], [24, 50, undefined, { 1: 2 }]);
  const s = new ViewerSync(fresh());
  const shown = s.heard({ theme: "sepia", font_size: "big", recent: "no" } as unknown as ViewerPrefs, fresh());
  equal(shown, fresh());
  equal(readPrefs({ fontSize: "13", theme: "dark", recent: {} } as never), { ...defaultPrefs, theme: "dark" });
});
