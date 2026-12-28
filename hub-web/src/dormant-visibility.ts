export const DORMANT_STORAGE_KEY = "cas-commander:dormant";
export const DORMANT_QUERY_PARAM = "dormant";

export interface DormantVisibilityStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

const ENABLED = new Set(["1", "true", "yes", "on"]);

function enabledFlag(value: string | null | undefined): boolean | undefined {
  if (value === null || value === undefined) return undefined;
  return ENABLED.has(value.trim().toLowerCase());
}

export function dormantRevealed(search: string, storage: DormantVisibilityStorage | undefined): boolean {
  const fromRoute = enabledFlag(new URLSearchParams(search).get(DORMANT_QUERY_PARAM));
  if (fromRoute !== undefined) return fromRoute;
  return enabledFlag(storage?.getItem(DORMANT_STORAGE_KEY)) ?? false;
}

export function saveDormantRevealed(storage: DormantVisibilityStorage | undefined, revealed: boolean): void {
  if (!storage) return;
  if (revealed) storage.setItem(DORMANT_STORAGE_KEY, "1");
  else storage.removeItem(DORMANT_STORAGE_KEY);
}

export function dormantRoute(search: string, revealed: boolean): string {
  const params = new URLSearchParams(search);
  if (revealed) params.set(DORMANT_QUERY_PARAM, "1");
  else params.delete(DORMANT_QUERY_PARAM);
  const query = params.toString();
  return query ? `?${query}` : "";
}

export function dormantCommandLabel(revealed: boolean): { title: string; hint: string } {
  return revealed
    ? { title: "Hide dormant sessions", hint: "List only sessions with a live supervisor" }
    : { title: "Show dormant sessions", hint: "Sessions without a live supervisor, for recovery" };
}
