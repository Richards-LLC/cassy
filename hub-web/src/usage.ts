import { NOTICE_KIND } from "./operator-notices";
import type { AttentionItem } from "./types";

export const USAGE_ACTIONS = {
  "pair.code": "HUB-J1",
  "pair.link": "HUB-J2",
  "conversation.open": "HUB-J3",
  "history.older": "HUB-J4",
  "history.scroll_older": "HUB-J23",
  "reply.typed": "HUB-J5",
  "reply.voice": "HUB-J6",
  "ask.answer": "HUB-J7",
  "machine.switch": "HUB-J8",
  "phone.conversation.open": "HUB-J9",
  "scheme.change": "HUB-J10",
  "connection.recovered": "HUB-J11",
  "network.switch": "HUB-J12",
  "session.launch": "HUB-J13",
  "session.compare": "HUB-J14",
  "attention.delivery": "HUB-J15",
  "session.end": "HUB-J16",
  "fleet.operation": "HUB-J17",
  "supervisor.control": "HUB-J18",
  "supervisor.command": "HUB-J27",
  "inbox.open": "HUB-J19",
  "write-grant": "HUB-J20",
  "app-switch.explorer": "HUB-J21",
  "rich-content.inspect": "HUB-J22",
  "reply.attachment": "HUB-J24",
  "show-work.toggle": "HUB-J25",
  "worker.timeline": "HUB-J25",
  "team.open": "HUB-J26",
  "crown.bestow": "HUB-J28",
  "pairing.create": "HUB-J29",
  "broadcast.send": "HUB-J30",
  "directory.open": "HUB-J31",
} as const;

export type UsageAction = keyof typeof USAGE_ACTIONS;

export interface UsageEntry {
  day: string;
  action: string;
  journey: string;
  count: number;
}

interface UsageState {
  days: Record<string, Record<string, number>>;
  sent: Record<string, Record<string, number>>;
}

export const USAGE_STORAGE_KEY = "commander.usage.v1";
export const USAGE_RETENTION_DAYS = 35;

type Store = Pick<Storage, "getItem" | "setItem">;

function day(now: Date): string {
  return now.toISOString().slice(0, 10);
}

function total(actions: Record<string, number> | undefined): number {
  return Object.entries(actions ?? {}).reduce((sum, [action, count]) => sum + (action in USAGE_ACTIONS && count > 0 ? count : 0), 0);
}

export class UsageCounter {
  constructor(private readonly store: Store | null = safeLocalStorage(), private readonly clock: () => Date = () => new Date()) {}

  private read(): UsageState {
    try {
      const parsed = JSON.parse(this.store?.getItem(USAGE_STORAGE_KEY) ?? "null") as Partial<UsageState> | null;
      if (parsed && typeof parsed.days === "object" && typeof parsed.sent === "object") return { days: parsed.days ?? {}, sent: parsed.sent ?? {} };
    } catch {  }
    return { days: {}, sent: {} };
  }

  private write(state: UsageState): void {
    const oldest = day(new Date(this.clock().getTime() - (USAGE_RETENTION_DAYS - 1) * 86_400_000));
    for (const key of Object.keys(state.days)) if (key < oldest) delete state.days[key];
    for (const days of Object.values(state.sent)) for (const key of Object.keys(days)) if (key < oldest) delete days[key];
    try { this.store?.setItem(USAGE_STORAGE_KEY, JSON.stringify(state)); } catch {  }
  }

  count(action: UsageAction): void {
    const state = this.read();
    const today = day(this.clock());
    const counts = (state.days[today] ??= {});
    counts[action] = (counts[action] ?? 0) + 1;
    this.write(state);
  }

  pending(machineId: string): UsageEntry[] {
    const state = this.read();
    const sent = state.sent[machineId] ?? {};
    const entries: UsageEntry[] = [];
    for (const [key, actions] of Object.entries(state.days).sort(([a], [b]) => a.localeCompare(b))) {
      if (total(actions) === sent[key]) continue;
      for (const [action, count] of Object.entries(actions)) {
        const journey = USAGE_ACTIONS[action as UsageAction];
        if (journey && count > 0) entries.push({ day: key, action, journey, count });
      }
    }
    return entries;
  }

  accepted(machineId: string, entries: readonly UsageEntry[]): void {
    const state = this.read();
    const sent = (state.sent[machineId] ??= {});
    const days = new Map<string, number>();
    for (const entry of entries) days.set(entry.day, (days.get(entry.day) ?? 0) + entry.count);
    for (const [key, sum] of days) sent[key] = sum;
    this.write(state);
  }

  private queue: Promise<void> = Promise.resolve();

  flushQueued(machines: () => readonly { id: string; post: (entries: UsageEntry[]) => Promise<unknown> }[]): Promise<void> {
    this.queue = this.queue.then(() => this.flush(machines()));
    return this.queue;
  }

  async flush(machines: readonly { id: string; post: (entries: UsageEntry[]) => Promise<unknown> }[]): Promise<void> {
    for (const machine of machines) {
      const entries = this.pending(machine.id);
      if (entries.length === 0) continue;
      try {
        await machine.post(entries);
        this.accepted(machine.id, entries);
      } catch {  }
    }
  }
}

function safeLocalStorage(): Store | null {
  try { return typeof localStorage === "undefined" ? null : localStorage; } catch { return null; }
}

export const usage = new UsageCounter();

export function countUsage(action: UsageAction): void {
  usage.count(action);
}

export function bindRichInspectionUsage(root: HTMLElement, counter: Pick<UsageCounter, "count"> = usage): void {
  // Native toggle tasks coalesce: a quick open/close can report only closed.
  // Summary activation (including keyboard) sees the state before the default
  // action, so each opening counts once even if no open toggle is delivered.
  root.addEventListener("click", event => {
    if (event.defaultPrevented) return;
    const source = event.target instanceof Element ? event.target.closest('[data-action="source"]') : null;
    if (source?.getAttribute("data-showing") === "source") counter.count("rich-content.inspect");
    const summary = event.target instanceof Element ? event.target.closest("summary") : null;
    const detail = summary?.parentElement;
    if (detail instanceof HTMLDetailsElement && !detail.open && detail.closest(".rich-diagram, .rich-diff")) counter.count("rich-content.inspect");
  });
}

export function countAttentionDelivery(items: readonly Pick<AttentionItem, "kind" | "acknowledgedAt">[], counter: Pick<UsageCounter, "count"> = usage): void {
  if (items.some(item => item.kind === NOTICE_KIND && !item.acknowledgedAt)) counter.count("attention.delivery");
}
