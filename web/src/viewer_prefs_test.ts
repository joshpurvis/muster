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
  /** `kept`: what the page before a reload left in this browser. */
  constructor(public daemon: Daemon, public shows: Viewer, kept: { mirror?: boolean; unsent?: ViewerPrefs } = {}) {
    this.sync = new ViewerSync(shows, kept.mirror);
    if (kept.unsent) this.shows = this.sync.restore(kept.unsent, shows);
  }
  hello() {
    this.connect();
    this.send();
    return this;
  }
  /** A hello, without the preference changes that follow it. */
  connect(seedArrives = true) {
    this.heard();
    const seed = this.sync.seed();
    if (seed && seedArrives) {
      this.daemon.set({ seed_viewer: seed });
      this.heard();
      this.sync.seeded();
    }
    return seed;
  }
  heard() {
    this.shows = this.sync.heard(structuredClone(this.daemon.viewer), this.shows);
  }
  change(c: Partial<Viewer>) {
    this.shows = { ...this.shows, ...c };
  }
  /** Start a `prefs.set`; the call returned lets the daemon handle it, then answer. */
  start() {
    const change = this.sync.changes(this.shows);
    return change && {
      viewer: change.viewer,
      handled: () => (this.daemon.set({ viewer: change.viewer }), this.heard()),
      answered: () => (this.shows = this.sync.confirmed(change, this.shows)),
    };
  }
  send() {
    const call = this.start();
    call?.handled();
    call?.answered();
    return call?.viewer ?? null;
  }
  /** Reload the page: what this browser kept is all the next one starts from. */
  reload() {
    return new Browser(this.daemon, this.shows, { mirror: this.sync.mirrors, unsent: this.sync.changes(this.shows)?.viewer });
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
  laptop.reload().hello();
  equal(d.viewer, { theme: "light" });
  // The desktop, with years of preferences, connects last: all but the theme are its own.
  new Browser(d, fresh({ theme: "dark", fontSize: 18, usageHidden: ["codex"] })).hello();
  equal([d.viewer.theme, d.viewer.font_size, d.viewer.usage_hidden], ["light", 18, ["codex"]]);
});

Deno.test("a new browser whose first change was cut off still sends only that change", () => {
  const established = fresh({ theme: "dark", fontSize: 18, usageHidden: ["codex"], coldDismissed: ["3:100"] });
  for (const reloads of [false, true]) {
    const d = new Daemon();
    let laptop = new Browser(d, fresh()).hello();
    laptop.change({ theme: "light" });
    laptop.start(); // the connection drops before the daemon has it
    if (reloads) laptop = laptop.reload();
    equal(laptop.shows.theme, "light");
    equal(laptop.connect(), null, "nothing of its own to hand over");
    equal(laptop.send(), { theme: "light" });
    // The desktop connects last, and all it had but the theme goes up.
    const desk = new Browser(d, established).hello();
    equal([desk.shows, laptop.sync.mirrors], [{ ...established, theme: "light" }, true]);
    laptop.heard();
    equal(laptop.shows, desk.shows);
  }
});

Deno.test("an established browser hands its preferences over again if the first time was cut off", () => {
  const d = new Daemon();
  const desk = new Browser(d, fresh({ theme: "dark", fontSize: 18 }));
  equal(desk.connect(false)?.font_size, 18);
  desk.change({ fontSize: 20 });
  equal([d.viewer, desk.sync.mirrors], [{}, false]);
  equal(Object.keys(desk.connect()!).length, 15);
  equal([d.viewer.font_size, desk.shows.fontSize, desk.sync.mirrors], [18, 20, true], "as it was before the change");
  equal(desk.send(), { font_size: 20 });
  // A reload in between takes what the browser had kept by then.
  const d2 = new Daemon();
  const again = new Browser(d2, fresh({ theme: "dark", fontSize: 18 }));
  again.connect(false);
  equal(again.reload().connect()?.font_size, 18);
});

Deno.test("the answer to an older change never undoes a newer one, not even one back to the old value", () => {
  const d = new Daemon();
  const a = new Browser(d, fresh()).hello();
  a.change({ theme: "dark", fontSize: 15 });
  const first = a.start()!;
  a.change({ theme: "system" });
  first.handled();
  equal([a.shows.theme, d.viewer.theme], ["system", "dark"], "the event of the first change");
  first.answered();
  equal([a.shows.theme, a.shows.fontSize], ["system", 15], "and its answer");
  equal(a.send(), { theme: "system" });
  equal([a.shows.theme, d.viewer.theme, a.send()], ["system", "system", null]);
});

Deno.test("another window's later choice shows once this page's own change is confirmed", () => {
  const d = new Daemon();
  d.set({ viewer: toWire(fresh()) as ViewerPrefs });
  const [a, b] = [new Browser(d, fresh()).hello(), new Browser(d, fresh()).hello()];
  a.change({ theme: "dark" });
  const call = a.start()!;
  call.handled();
  b.change({ theme: "light" });
  b.send();
  a.heard();
  equal(a.shows.theme, "dark", "still waiting");
  call.answered();
  equal([a.shows.theme, a.send(), d.viewer.theme], ["light", null, "light"]);
});

Deno.test("a change a reload cut off is shown and sent by the next page", () => {
  const d = new Daemon();
  const a = new Browser(d, fresh()).hello();
  a.change({ fontSize: 20, hiddenRuns: { 4: 2 } });
  a.start();
  // The mirror in localStorage may be older than the change.
  const next = new Browser(d, fresh(), { mirror: true, unsent: a.sync.changes(a.shows)!.viewer });
  equal([next.shows.fontSize, next.shows.hiddenRuns], [20, { 4: 2 }]);
  equal(next.connect(), null);
  equal(next.send(), { font_size: 20, hidden_runs: { 4: 2 } });
  equal(next.reload().sync.changes(next.shows), null, "once");
  // Something else in its place is ignored.
  for (const unsent of [null, "x", [1], { theme: "sepia", nope: 1 }]) {
    const s = new ViewerSync(fresh(), true);
    equal([s.restore(unsent, fresh()), s.changes(fresh())], [fresh(), null]);
  }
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
  equal([s.seed(), s.changes(mine), s.mirrors], [null, null, false]);
  equal(s.heard({}, mine), mine);
  const change = s.changes(mine)!;
  equal(change.viewer, { theme: "dark" });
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
