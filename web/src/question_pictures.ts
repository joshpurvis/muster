// A data URI is ASCII. The byte budget holds a whole 48 MiB batch after base64
// expansion, with room for headers. The count also bounds tiny images.
export class QuestionPictureCache {
  private readonly recent = new Map<string, string>();
  private readonly pending = new Map<string, Promise<string>>();
  private bytes = 0;

  constructor(
    private readonly fetch: (id: number, index: number) => Promise<string>,
    private readonly budget = (64 << 20) + 4096,
  ) {}

  load(id: number, index: number): Promise<string> {
    const key = `${id}:${index}`;
    const hit = this.recent.get(key);
    if (hit !== undefined) {
      this.recent.delete(key);
      this.recent.set(key, hit);
      return Promise.resolve(hit);
    }
    const loading = this.pending.get(key);
    if (loading) return loading;
    const request = this.fetch(id, index).then((src) => {
      this.recent.set(key, src);
      this.bytes += src.length;
      for (const [old, value] of this.recent) {
        if (this.bytes <= this.budget && this.recent.size <= 256) break;
        this.recent.delete(old);
        this.bytes -= value.length;
      }
      return src;
    }).finally(() => this.pending.delete(key));
    this.pending.set(key, request);
    return request;
  }

  invalidate(id: number, index: number, src: string) {
    const key = `${id}:${index}`;
    if (this.recent.get(key) !== src) return;
    this.recent.delete(key);
    this.bytes -= src.length;
  }
}
