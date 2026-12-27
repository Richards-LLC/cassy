export const DISMISSED_ASKS_STORAGE_KEY = "cas.commander.dismissed-asks.v1";
export const DISMISSED_ASKS_PER_THREAD = 50;
export const DISMISSED_ASKS_THREADS = 40;

export interface DismissedAsksStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

type Store = Record<string, number[]>;

function read(storage: DismissedAsksStorage | undefined): Store {
  if (!storage) return {};
  try {
    const parsed: unknown = JSON.parse(storage.getItem(DISMISSED_ASKS_STORAGE_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const store: Store = {};
    for (const [thread, ids] of Object.entries(parsed as Record<string, unknown>)) {
      if (Array.isArray(ids)) store[thread] = ids.filter((id): id is number => Number.isSafeInteger(id));
    }
    return store;
  } catch {
    return {};
  }
}

export function loadDismissedAsks(storage: DismissedAsksStorage | undefined, thread: string): number[] {
  return read(storage)[thread] ?? [];
}

export function saveDismissedAsks(storage: DismissedAsksStorage | undefined, thread: string, ids: readonly number[]): void {
  if (!storage) return;
  const store = read(storage);
  delete store[thread];
  if (ids.length) store[thread] = [...new Set(ids)].slice(-DISMISSED_ASKS_PER_THREAD);
  const threads = Object.keys(store);
  for (const stale of threads.slice(0, Math.max(0, threads.length - DISMISSED_ASKS_THREADS))) delete store[stale];
  try { storage.setItem(DISMISSED_ASKS_STORAGE_KEY, JSON.stringify(store)); } catch {  }
}
