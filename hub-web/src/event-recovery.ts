export { CoalescedRefresh } from "./catalog-refresh";

export class EventRecovery {
  private epoch?: string;
  private high = 0;
  private revisions = new Map<number, number>();
  begin(epoch: string, oldest: number, latest: number): "epoch_changed" | "retention_gap" | undefined {
    const changed = this.epoch !== undefined && this.epoch !== epoch;
    const gap = this.high > 0 && oldest > this.high + 1;
    if (changed || latest < this.high) { this.high = 0; this.revisions.clear(); }
    this.epoch = epoch;
    return changed ? "epoch_changed" : gap ? "retention_gap" : undefined;
  }
  accept(sequence: number, revision: number): { deliver: boolean; gap: boolean } {
    const known = this.revisions.get(sequence);
    if (known !== undefined && revision <= known) return { deliver: false, gap: false };
    const gap = this.high > 0 && sequence > this.high + 1;
    if (known === undefined && sequence < this.high - 1024) return { deliver: false, gap: false };
    this.revisions.set(sequence, revision);
    this.high = Math.max(this.high, sequence);
    while (this.revisions.size > 1024) this.revisions.delete(this.revisions.keys().next().value!);
    return { deliver: true, gap };
  }
}
