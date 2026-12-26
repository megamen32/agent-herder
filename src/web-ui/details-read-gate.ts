/** Events may arrive faster than a native history read. Keep that read current until it settles; only explicit
 * reloads or session changes supersede it. An event during the read asks for one more read; a timer poll does not. */
export class DetailsReadGate {
  private revision = 0;
  private pending?: { key: string; revision: number; again: boolean };
  begin(key: string, explicit: boolean, poll = false): number | undefined {
    if (!explicit && this.pending?.key === key) { this.pending.again ||= !poll; return undefined; }
    const revision = ++this.revision;
    this.pending = { key, revision, again: false };
    return revision;
  }
  isCurrent(revision: number): boolean { return revision === this.revision; }
  /** True when the finished read may already be older than an event that came during it. */
  finish(revision: number): boolean {
    if (this.pending?.revision !== revision) return false;
    const { again } = this.pending;
    this.pending = undefined;
    return again;
  }
  invalidate(): void { ++this.revision; this.pending = undefined; }
}
