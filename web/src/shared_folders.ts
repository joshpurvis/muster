// The channel folders every window shares, kept by the daemon (src/channel_folders.rs). A change
// shows here at once and is sent with the revision it was made from; when another window changed
// the folders first, the daemon refuses it and it is made again on the newer list.
import type { ChannelFolder, FolderChange } from "./layout/channelFolders.ts";

export interface SharedFolders {
  folders: ChannelFolder[];
  revision: number;
}

export interface FolderDaemon {
  save(s: SharedFolders): Promise<SharedFolders>;
  load(): Promise<SharedFolders>;
}

const TRIES = 5;

export class FolderSync {
  private saved: SharedFolders = { folders: [], revision: 0 };
  /** The newest revision heard on this connection: nothing older replaces it. */
  private newest = 0;
  /** Changes the daemon hasn't confirmed, oldest first. */
  private waiting: FolderChange[] = [];
  private sending = false;

  constructor(
    private daemon: FolderDaemon,
    private show: (folders: ChannelFolder[]) => void,
    private failed: (e: unknown) => void,
    /** A change was given up: another window removed the folder it needs. */
    private gone: () => void,
  ) {}

  /** The daemon's folders, in a hello, an event or a reply. They can arrive out of order: an event
   * overtakes the hello that was read before it. */
  heard(s: SharedFolders) {
    if (s.revision < this.newest) return;
    this.newest = s.revision;
    this.saved = s;
    this.draw();
  }

  /** The connection closed. The next one may reach a daemon that counts from its own start. */
  disconnected() {
    this.newest = 0;
  }

  change(c: FolderChange) {
    this.waiting.push(c);
    this.draw();
    void this.send();
  }

  private folders(): ChannelFolder[] {
    return this.waiting.reduce((f, c) => c(f) ?? f, this.saved.folders);
  }

  private draw() {
    this.show(this.folders());
  }

  /** Give up the waiting changes that can't be made on the daemon's list any more. */
  private prune() {
    let folders = this.saved.folders;
    const able = this.waiting.filter((c) => {
      const next = c(folders);
      folders = next ?? folders;
      return next !== null;
    });
    if (able.length === this.waiting.length) return;
    this.waiting = able;
    this.draw();
    this.gone();
  }

  private async send() {
    if (this.sending) return;
    this.sending = true;
    let tries = 0;
    for (;;) {
      this.prune();
      const sent = this.waiting.length;
      if (!sent) break;
      const { revision } = this.saved;
      try {
        const now = await this.daemon.save({ folders: this.folders(), revision });
        this.waiting.splice(0, sent);
        this.heard(now);
        tries = 0;
      } catch (e) {
        // Another window changed them first. Its change usually arrives before this refusal; when
        // it didn't, ask for the list as it is now.
        if (this.saved.revision === revision) await this.daemon.load().then((s) => this.heard(s), () => {});
        if (this.saved.revision !== revision && ++tries < TRIES) continue;
        this.waiting.splice(0, sent);
        this.draw();
        this.failed(e);
        tries = 0;
      }
    }
    this.sending = false;
  }
}
