export const HELD_SEND_RETRY_MS = 1_000;

export class HeldSendFlushes {
  private readonly active = new Map<string, { again: boolean; work: () => Promise<void | "waiting"> }>();
  private readonly retries = new Map<string, ReturnType<typeof setTimeout>>();

  constructor(private readonly retryMs = HELD_SEND_RETRY_MS) {}

  async run(key: string, work: () => Promise<void | "waiting">): Promise<void> {
    const current = this.active.get(key);
    if (current) {
      current.again = true;
      current.work = work;
      return;
    }
    const entry: { again: boolean; work: () => Promise<void | "waiting"> } = { again: false, work };
    this.active.set(key, entry);
    let result: void | "waiting";
    try {
      do {
        entry.again = false;
        result = await entry.work();
      } while (entry.again);
    } finally {
      this.active.delete(key);
    }
    if (result === "waiting" && !this.retries.has(key)) {
      const latest = entry.work;
      this.retries.set(key, setTimeout(() => {
        this.retries.delete(key);
        void this.run(key, latest);
      }, this.retryMs));
    }
  }
}

export async function drainHeld<T>(queue: T[], dispatch: (entry: T) => Promise<false | (() => Promise<void> | void)>): Promise<void> {
  while (queue.length) {
    const entry = queue[0]!;
    const settle = await dispatch(entry);
    if (!settle) return;
    const index = queue.indexOf(entry);
    if (index >= 0) queue.splice(index, 1);
    await settle();
  }
}
