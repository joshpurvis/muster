import {
  addFolder, changeFolder, type ChannelFolder, fileChannel, type FolderChange, foldersShown, madeIn, type MadeFolders,
  newFolderId, nowMade, placeFolder, removeFolder,
} from "./layout/channelFolders.ts";
import { FolderSync, type SharedFolders } from "./shared_folders.ts";

function equal(a: unknown, b: unknown, what = "") {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}\n got ${JSON.stringify(a)}\nwant ${JSON.stringify(b)}`);
}
const folder = (id: number, name: string, members: number[] = [], collapsed = false): ChannelFolder => ({ id, name, collapsed, members });
const names = (f: ChannelFolder[] | null) => (f ?? []).map((x) => x.name).join();
const later = () => new Promise((r) => setTimeout(r));

/** The daemon's side: refuses a change made from an older revision, and tells every window. */
class Daemon {
  saved: SharedFolders = { folders: [], revision: 0 };
  windows: FolderSync[] = [];
  loads = 0;
  down = false;
  load = async (): Promise<SharedFolders> => {
    this.loads++;
    await later();
    if (this.down) throw new Error("not connected");
    return this.saved;
  };
  save = async (s: SharedFolders): Promise<SharedFolders> => {
    await later();
    if (this.down) throw new Error("not connected");
    if (s.revision !== this.saved.revision) throw new Error("the channel folders changed in another window; try again");
    this.saved = { folders: s.folders, revision: s.revision + 1 };
    for (const w of this.windows) w.heard(this.saved);
    return this.saved;
  };
  window() {
    const w = { shows: [] as ChannelFolder[], errors: [] as string[], gone: 0, sync: null as unknown as FolderSync };
    w.sync = new FolderSync(this, (f) => (w.shows = f), (e) => w.errors.push(String(e)), () => w.gone++);
    w.sync.heard(this.saved);
    this.windows.push(w.sync);
    return w;
  }
  async settle() {
    for (let i = 0; i < 30; i++) await later();
  }
}

Deno.test("windows that change the folders at the same time keep both changes", async () => {
  const d = new Daemon();
  const [a, b] = [d.window(), d.window()];
  // Each goes on with the id it gave its own folder, as the sidebar does (ChannelFolders.tsx).
  const [work, home] = [newFolderId(), newFolderId()];
  a.sync.change(addFolder(work, "Work"));
  b.sync.change(addFolder(home, "Home"));
  b.sync.change((f) => fileChannel(f, 7, home));
  b.sync.change(changeFolder(home, { collapsed: true }));
  equal([names(a.shows), names(b.shows)], ["Work", "Home"], "shown before the daemon answers");
  await d.settle();
  equal(a.shows, b.shows);
  equal(a.shows, d.saved.folders);
  equal([...a.shows].sort((x, y) => x.name < y.name ? -1 : 1),
    [folder(home, "Home", [7], true), folder(work, "Work")]);
  equal([a.errors, b.errors, a.gone, b.gone], [[], [], 0, 0]);
});

Deno.test("a new folder's id is one every client reads exactly, and not one another window picks", () => {
  const ids = Array.from({ length: 1000 }, newFolderId);
  equal(ids.every((id) => Number.isSafeInteger(id) && id > 0 && id < 2 ** 48), true);
  equal(new Set(ids).size, 1000);
});

Deno.test("a channel stays in its folder when the one it was to go into is removed meanwhile", async () => {
  const d = new Daemon();
  d.saved = { folders: [folder(1, "Work", [7]), folder(2, "Home")], revision: 4 };
  const [a, b] = [d.window(), d.window()];
  a.sync.change(removeFolder(2));
  b.sync.change((f) => fileChannel(f, 7, 2));
  b.sync.change(changeFolder(1, { name: "Shop" }));
  equal(b.shows.map((f) => f.members), [[], [7]], "shown before the daemon answers");
  await d.settle();
  equal(d.saved.folders, [folder(1, "Shop", [7])], "its other change is still made");
  equal([a.shows, b.shows], [d.saved.folders, d.saved.folders]);
  equal([a.gone, b.gone, b.errors], [0, 1, []], "said once, where the channel was moved");
  // Removed before the change is even made.
  b.sync.change((f) => fileChannel(f, 7, 2));
  await d.settle();
  equal([b.shows, b.gone, d.saved.revision], [d.saved.folders, 2, 6]);
  // Out of every folder is always possible.
  b.sync.change((f) => fileChannel(f, 7, 0));
  await d.settle();
  equal([b.shows, b.gone], [[folder(1, "Shop")], 2]);
});

Deno.test("a hello that a newer event overtook doesn't bring the older folders back", async () => {
  const d = new Daemon();
  d.saved = { folders: [folder(1, "Work")], revision: 8 };
  const a = d.window();
  const hello = d.saved;
  a.sync.disconnected();
  d.saved = { folders: [folder(1, "Work"), folder(2, "Home")], revision: 9 };
  a.sync.heard(d.saved);
  a.sync.heard(hello);
  equal(names(a.shows), "Work,Home");
  a.sync.change(changeFolder(1, { name: "Shop" }));
  await d.settle();
  equal([names(d.saved.folders), a.errors, d.loads], ["Shop,Home", [], 0], "and the next change is made on the newer ones");
  // After a reconnect another daemon can answer, one that has counted less far.
  a.sync.disconnected();
  a.sync.heard({ folders: [folder(3, "Other")], revision: 2 });
  equal(names(a.shows), "Other");
});

Deno.test("a window that missed another's change asks for the folders and makes its own on them", async () => {
  const d = new Daemon();
  d.saved = { folders: [folder(1, "Work")], revision: 8 };
  const a = d.window();
  // Changed without `a` hearing of it.
  d.saved = { folders: [folder(1, "Work"), folder(2, "Home")], revision: 9 };
  a.sync.change((f) => fileChannel(f, 7, 1));
  await d.settle();
  equal(d.saved, { folders: [folder(1, "Work", [7]), folder(2, "Home")], revision: 10 });
  equal([a.shows, a.errors, d.loads], [d.saved.folders, [], 1]);
});

Deno.test("a change the daemon can't save is taken back and said once", async () => {
  const d = new Daemon();
  const a = d.window();
  a.sync.change(addFolder(1, "Work"));
  await d.settle();
  d.down = true;
  a.sync.change(removeFolder(1));
  equal(a.shows, []);
  await d.settle();
  equal([names(a.shows), a.errors], ["Work", ["Error: not connected"]]);
  // An event older than what this window has is ignored.
  a.sync.heard({ folders: [], revision: 0 });
  equal(names(a.shows), "Work");
});

Deno.test("every folder change gives the same list made twice", () => {
  const list = [folder(1, "A", [1]), folder(2, "B", [2], true), folder(3, "C")];
  const changes: [FolderChange, string][] = [
    [addFolder(4, "D"), "D,A,B,C"],
    [addFolder(2, "D"), "A,B,C"],
    [changeFolder(2, { name: "Bee", collapsed: false }), "A,Bee,C"],
    [removeFolder(1), "B,C"],
    [placeFolder(3, 1, false), "C,A,B"],
    [placeFolder(1, 2, true), "B,A,C"],
    [placeFolder(9, 1, true), "A,B,C"],
    [placeFolder(1, 9, true), "A,B,C"],
    [(f) => fileChannel(f, 1, 3), "A,B,C"],
    [(f) => fileChannel(f, 1, 0), "A,B,C"],
  ];
  for (const [change, want] of changes) {
    const once = change(list)!;
    equal(names(once), want);
    equal(change(once), once, want);
  }
  equal(names(list), "A,B,C", "the list itself is left alone");
});

Deno.test("a window shows folders with its channels and empty ones, never another window's", () => {
  const list = [folder(1, "Here", [1, 5]), folder(2, "There", [2]), folder(3, "Empty"), folder(4, "Archived", [99])];
  const live = new Set([1, 2, 3, 5]);
  const shown = (here: number[], made: number[] = []) => names(foldersShown(list, new Set(here), live, new Set(made)));
  equal(shown([1, 3]), "Here,Empty,Archived");
  equal(shown([2]), "There,Empty,Archived");
  equal(shown([]), "", "a window without channels");
  equal(shown([], [3]), "Empty", "but the folder just made in it");
  equal(shown([1, 2, 3, 5]), names(list), "one window with every channel shows them all");
  equal(shown([1, 3], [2]), "Here,Empty,Archived", "made here, but filled in another window since");
  equal(shown([], [2, 4]), "Archived");
});

Deno.test("a folder counts as made here only in the window it was made in", () => {
  let made: MadeFolders = { window: null, ids: new Set() };
  made = nowMade(made, 1, 10);
  made = nowMade(made, 1, 11);
  equal([[...madeIn(made, 1)], [...madeIn(made, 2)]], [[10, 11], []]);
  made = nowMade(made, 2, 12);
  equal([[...madeIn(made, 1)], [...madeIn(made, 2)]], [[], [12]]);
});
