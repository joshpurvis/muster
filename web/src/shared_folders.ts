// The channel folders every window shares, kept by the daemon (src/channel_folders.rs). A change
// shows here at once and is sent with the revision it was made from; when another window changed
// the folders first, the daemon refuses it and it is made again on the newer list.
import type { ChannelFolder, FolderChange } from "./layout/channelFolders.ts";

export interface SharedFolders {
  folders: ChannelFolder[];
  revision: number;
}

const TRIES = 5;

export class FolderSync {
  private saved: SharedFolders = { folders: [], revision: 0 };
  /** Changes the daemon hasn't confirmed, oldest first. */
  private waiting: FolderChange[] = [];
  private sending = false;

  constructor(
    private save: (s: SharedFolders) => Promise<SharedFolders>,
    private show: (folders: ChannelFolder[]) => void,
    private failed: (e: unknown) => void,
  ) {}

  /** The daemon's folders in a hello. */
  hello(s: SharedFolders) {
    this.saved = s;
    this.draw();
  }

  /** The daemon's folders in an event or a reply (which may come late). */
  heard(s: SharedFolders) {
    if (s.revision >= this.saved.revision) this.hello(s);
  }

  change(c: FolderChange) {
    this.waiting.push(c);
    this.draw();
    void this.send();
  }

  private folders(): ChannelFolder[] {
    return this.waiting.reduce((f, c) => c(f), this.saved.folders);
  }

  private draw() {
    this.show(this.folders());
  }

  private async send() {
    if (this.sending) return;
    this.sending = true;
    let tries = 0;
    while (this.waiting.length) {
      const sent = this.waiting.length;
      const { revision } = this.saved;
      try {
        const now = await this.save({ folders: this.folders(), revision });
        this.waiting.splice(0, sent);
        this.heard(now);
        tries = 0;
      } catch (e) {
        // The newer folders (`channel_folders_changed`) arrive before the refusal.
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
