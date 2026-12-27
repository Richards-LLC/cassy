import type { HubSession } from "./types";

export interface SessionSelection {
  readonly machineId: string;
  readonly session?: string;
}

export interface SelectionState {
  readonly current?: SessionSelection;
  readonly history: readonly SessionSelection[];
}

export interface SelectionStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export const SELECTION_HISTORY_LIMIT = 20;
const STORAGE_KEY = "cas-commander:selection";
const SELECTION_SCHEMA_VERSION = 1;

export function sameSelection(a: SessionSelection | undefined, b: SessionSelection | undefined): boolean {
  if (!a || !b) return a === b;
  return a.machineId === b.machineId && (a.session ?? "") === (b.session ?? "");
}

export function selectSelection(state: SelectionState, next: SessionSelection): SelectionState {
  if (sameSelection(state.current, next)) return state;
  const history = state.current ? [...state.history, state.current].slice(-SELECTION_HISTORY_LIMIT) : state.history;
  return { current: next, history };
}

export function selectionAfterPairing(machineId: string, repairing: boolean, current: SessionSelection | undefined): SessionSelection {
  return repairing && current?.session !== undefined ? { machineId: current.machineId, session: current.session } : { machineId };
}

export function forgetMachine(state: SelectionState, machineId: string): SelectionState {
  return {
    current: state.current?.machineId === machineId ? undefined : state.current,
    history: state.history.filter((entry) => entry.machineId !== machineId),
  };
}

export function loadStoredSelection(storage: SelectionStorage | undefined): SessionSelection | undefined {
  if (!storage) return undefined;
  try {
    const raw = storage.getItem(STORAGE_KEY);
    if (!raw) return undefined;
    const candidate = JSON.parse(raw) as Record<string, unknown>;
    if (candidate?.version !== SELECTION_SCHEMA_VERSION) return undefined;
    if (typeof candidate.machineId !== "string" || candidate.machineId.length === 0) return undefined;
    if (candidate.session !== undefined && typeof candidate.session !== "string") return undefined;
    return candidate.session === undefined
      ? { machineId: candidate.machineId }
      : { machineId: candidate.machineId, session: candidate.session };
  } catch {
    return undefined;
  }
}

export function saveStoredSelection(storage: SelectionStorage | undefined, selection: SessionSelection): void {
  if (!storage) return;
  try {
    storage.setItem(STORAGE_KEY, JSON.stringify({ version: SELECTION_SCHEMA_VERSION, ...selection }));
  } catch {
  }
}

export function clearStoredSelection(storage: SelectionStorage | undefined): void {
  if (!storage) return;
  try {
    storage.removeItem(STORAGE_KEY);
  } catch {
  }
}

export function restorableSession(
  stored: SessionSelection | undefined,
  machineId: string,
  sessions: readonly HubSession[],
): string | undefined {
  if (!stored?.session || stored.machineId !== machineId) return undefined;
  return sessions.some((session) => session.name === stored.session) ? stored.session : undefined;
}

export function pairedSessionToOpen(sessions: readonly HubSession[]): string | undefined {
  return sessions.find((session) => session.liveness === "live" && !session.dormant && !session.unreachable)?.name;
}
