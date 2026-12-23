import {
  addFolder, changeFolder, type ChannelFolder, fileChannel, type FolderChange, foldersShown, placeFolder, removeFolder,
} from "./layout/channelFolders.ts";
import { FolderSync, type SharedFolders } from "./shared_folders.ts";

function equal(a: unknown, b: unknown, what = "") {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}\n got ${JSON.stringify(a)}\nwant ${JSON.stringify(b)}`);
}
const folder = (id: number, name: string, members: number[] = [], collapsed = false): ChannelFolder => ({ id, name, collapsed, members });
const names = (f: ChannelFolder[]) => f.map((x) => x.name).join();
const later = () => new Promise((r) => setTimeout(r));

/** The daemon's side: refuses a change made from an older revision, and tells every window. */
class Daemon {
  saved: SharedFolders = { folders: [], revision: 0 };
  windows: FolderSync[] = [];
  calls = 0;
  down = false;
  save = async (s: SharedFolders): Promise<SharedFolders> => {
    this.calls++;
    await later();
    if (this.down) throw new Error("not connected");
    if (s.revision !== this.saved.revision) throw new Error("the channel folders changed in another window; try again");
    this.saved = { folders: s.folders, revision: s.revision + 1 };
    for (const w of this.windows) w.heard(this.saved);
    return this.saved;
  };
  window() {
    const w = { shows: [] as ChannelFolder[], errors: [] as string[], sync: null as unknown as FolderSync };
    w.sync = new FolderSync(this.save, (f) => (w.shows = f), (e) => w.errors.push(String(e)));
    w.sync.hello(this.saved);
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
  // Both take id 1 for a new folder.
  a.sync.change(addFolder(1, "Work"));
  b.sync.change(addFolder(1, "Home"));
  b.sync.change((f) => fileChannel(f, 7, f.find((x) => x.name === "Home")!.id));
  equal([names(a.shows), names(b.shows)], ["Work", "Home"], "shown before the daemon answers");
  await d.settle();
  equal(a.shows, b.shows);
  equal(a.shows, d.saved.folders);
  equal([...a.shows].sort((x, y) => x.name < y.name ? -1 : 1).map((f) => [f.name, f.members]), [["Home", [7]], ["Work", []]]);
  equal(new Set(a.shows.map((f) => f.id)).size, 2, "each has its own id");
  equal([a.errors, b.errors], [[], []]);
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
    [addFolder(2, "D"), "D,A,B,C"],
    [changeFolder(2, { name: "Bee", collapsed: false }), "A,Bee,C"],
    [removeFolder(1), "B,C"],
    [placeFolder(3, 1, false), "C,A,B"],
    [placeFolder(1, 2, true), "B,A,C"],
    [placeFolder(9, 1, true), "A,B,C"],
    [placeFolder(1, 9, true), "A,B,C"],
    [(f) => fileChannel(f, 1, 3), "A,B,C"],
  ];
  for (const [change, want] of changes) {
    const once = change(list);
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
});
