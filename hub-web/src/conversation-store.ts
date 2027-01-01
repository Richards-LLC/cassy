import type { HubSession } from "./types";
export type StorageLike = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export type ConversationStoreOptions = {
  maxConversations?: number;
  maxValueChars?: number;
};

type Record_<T> = { value: T; updatedAt: number };

export const CONVERSATION_STORE_PREFIX = "cas-commander-conversation";

export class ConversationStore<T> {
  readonly key: string;
  private readonly maxConversations: number;
  private readonly maxValueChars: number;
  private readCleanupAttempted = false;

  constructor(
    private readonly storage: StorageLike | undefined,
    namespace: string,
    private readonly validate: (raw: unknown) => T | undefined,
    options: ConversationStoreOptions = {},
    private readonly now: () => number = Date.now,
  ) {
    this.key = `${CONVERSATION_STORE_PREFIX}:${namespace}:v1`;
    this.maxConversations = options.maxConversations ?? 50;
    this.maxValueChars = options.maxValueChars ?? 64_000;
  }

  entries(): Map<string, T> {
    return new Map([...this.read()].sort(([, a], [, b]) => a.updatedAt - b.updatedAt).map(([key, record]) => [key, record.value]));
  }

  get(conversation: string): T | undefined {
    return this.read().get(conversation)?.value;
  }

  set(conversation: string, value: T): boolean {
    return this.put(conversation, value) !== "too-long";
  }

  put(conversation: string, value: T): "kept" | "too-long" | "not-saved" {
    const records = this.read();
    const fits = JSON.stringify(value).length <= this.maxValueChars;
    records.delete(conversation);
    if (fits) records.set(conversation, { value, updatedAt: this.now() });
    const ordered = [...records].sort(([, a], [, b]) => a.updatedAt - b.updatedAt);
    while (ordered.length > this.maxConversations) ordered.shift();
    const written = this.write(new Map(ordered));
    return !fits ? "too-long" : written ? "kept" : "not-saved";
  }

  delete(conversation: string): void {
    const records = this.read();
    if (!records.delete(conversation)) return;
    this.write(records);
  }

  private read(): Map<string, Record_<T>> {
    let records = new Map<string, Record_<T>>();
    let raw: string | null = null;
    try { raw = this.storage?.getItem(this.key) ?? null; } catch { this.cleanupRead(records); return records; }
    if (raw === null) return records;
    let parsed: unknown;
    try { parsed = JSON.parse(raw); } catch { this.cleanupRead(records); return records; }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) { this.cleanupRead(records); return records; }
    let dropped = false;
    for (const [conversation, entry] of Object.entries(parsed as Record<string, unknown>)) {
      if (!entry || typeof entry !== "object") { dropped = true; continue; }
      const { value, updatedAt } = entry as { value?: unknown; updatedAt?: unknown };
      try {
        if (JSON.stringify(value ?? null).length > this.maxValueChars) { dropped = true; continue; }
        const narrowed = this.validate(value);
        if (narrowed === undefined) { dropped = true; continue; }
        records.set(conversation, { value: narrowed, updatedAt: typeof updatedAt === "number" && Number.isFinite(updatedAt) ? updatedAt : 0 });
      } catch { dropped = true; }
    }
    if (records.size > this.maxConversations) {
      records = new Map([...records].sort(([, a], [, b]) => a.updatedAt - b.updatedAt).slice(-this.maxConversations));
      dropped = true;
    }
    if (dropped) this.cleanupRead(records);
    return records;
  }

  private cleanupRead(records: Map<string, Record_<T>>): void {
    if (this.readCleanupAttempted) return;
    this.readCleanupAttempted = true;
    this.write(records);
  }

  private write(records: Map<string, Record_<T>>): boolean {
    if (!this.storage) return false;
    try {
      if (records.size) this.storage.setItem(this.key, JSON.stringify(Object.fromEntries(records)));
      else this.storage.removeItem(this.key);
      return true;
    } catch { return false; }
  }
}

export type EnumerableStorage = StorageLike & Pick<Storage, "key" | "length">;

export function purgeConversations(storage: EnumerableStorage | undefined, machineId?: string): void {
  if (!storage) return;
  const prefix = `${CONVERSATION_STORE_PREFIX}:`;
  let keys: string[] = [];
  try {
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key?.startsWith(prefix)) keys.push(key);
    }
  } catch { keys = []; }
  for (const key of keys) {
    try {
      if (machineId === undefined) { storage.removeItem(key); continue; }
      const raw = storage.getItem(key);
      const parsed: unknown = raw ? JSON.parse(raw) : undefined;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) { storage.removeItem(key); continue; }
      const kept = Object.fromEntries(Object.entries(parsed as Record<string, unknown>).filter(([conversation]) => !conversation.startsWith(`${machineId}:`)));
      if (Object.keys(kept).length) storage.setItem(key, JSON.stringify(kept)); else storage.removeItem(key);
    } catch { try { storage.removeItem(key); } catch {  } }
  }
}

export type Draft = {
  text: string;
  caret: number;
  id?: string;
  databaseId?: string;
  sessionStartedAt?: string;
};

export function validDraft(raw: unknown): Draft | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const { text, caret, id, databaseId, sessionStartedAt } = raw as Record<string, unknown>;
  if (typeof text !== "string" || !text.trim()) return undefined;
  const at = typeof caret === "number" && Number.isFinite(caret) ? Math.max(0, Math.min(Math.trunc(caret), text.length)) : text.length;
  return { text, caret: at, ...(typeof id === "string" && id.length > 0 && id.length <= 128 ? { id } : {}),
    ...(typeof databaseId === "string" && databaseId.length > 0 && databaseId.length <= 2000 ? { databaseId } : {}),
    ...(typeof sessionStartedAt === "string" && sessionStartedAt.length > 0 && sessionStartedAt.length <= 128 ? { sessionStartedAt } : {}) };
}

export type DraftSave = "kept" | "cleared" | "too-long" | "not-saved";

export function draftStore(storage: StorageLike | undefined, options: ConversationStoreOptions = {}): {
  load(): Map<string, Draft>;
  save(conversation: string, draft: Draft | undefined): DraftSave;
} {
  const store = new ConversationStore(storage, "drafts", validDraft, options);
  return {
    load: () => store.entries(),
    save: (conversation, draft) => {
      const valid = draft && validDraft(draft);
      if (!valid) { store.delete(conversation); return "cleared"; }
      return store.put(conversation, valid);
    },
  };
}

export type PendingSend = {
  id: string;
  target: string;
  text: string;
  state: "held" | "sending" | "unconfirmed" | "error";
  at: number;
  heldAt?: number;
  sentAt?: number;
  replyTo?: number;
  error?: string;
  session?: string;
  sessionStartedAt?: string;
};

const PENDING_STATES = new Set<PendingSend["state"]>(["held", "sending", "unconfirmed", "error"]);
export const MAX_PENDING_SENDS = 20;
export const PENDING_SEND_BOUNDS = { id: 128, target: 256, text: 64_000, error: 2_000, session: 256 } as const;

const finite = (value: unknown): number | undefined => (typeof value === "number" && Number.isFinite(value) ? value : undefined);

export function validPendingSend(raw: unknown): PendingSend | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const { id, target, text, state, at, heldAt, sentAt, replyTo, error, session, sessionStartedAt } = raw as Record<string, unknown>;
  if (typeof id !== "string" || !id || typeof target !== "string" || typeof text !== "string" || !text.trim()) return undefined;
  const B = PENDING_SEND_BOUNDS;
  if (id.length > B.id || target.length > B.target || text.length > B.text) return undefined;
  if ((typeof error === "string" && error.length > B.error) || (typeof session === "string" && session.length > B.session)) return undefined;
  if (typeof state !== "string" || !PENDING_STATES.has(state as PendingSend["state"])) return undefined;
  const when = finite(at);
  if (when === undefined) return undefined;
  return {
    id, target, text, state: state as PendingSend["state"], at: when,
    ...(finite(heldAt) === undefined ? {} : { heldAt: finite(heldAt) }),
    ...(finite(sentAt) === undefined ? {} : { sentAt: finite(sentAt) }),
    ...(finite(replyTo) === undefined ? {} : { replyTo: finite(replyTo) }),
    ...(typeof error === "string" ? { error } : {}),
    ...(typeof session === "string" ? { session } : {}),
    ...(typeof sessionStartedAt === "string" && sessionStartedAt.length > 0 && sessionStartedAt.length <= 128 ? { sessionStartedAt } : {}),
  };
}

export function validPendingSends(raw: unknown): PendingSend[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const sends = raw.flatMap((send) => validPendingSend(send) ?? []).slice(-MAX_PENDING_SENDS);
  return sends.length ? sends : undefined;
}

export function pendingSendStore(storage: StorageLike | undefined): {
  load(): Map<string, PendingSend[]>;
  save(conversation: string, sends: PendingSend[]): void;
} {
  const store = new ConversationStore(storage, "sends", validPendingSends);
  return {
    load: () => store.entries(),
    save: (conversation, sends) => {
      const kept = sends.flatMap((send) => validPendingSend(send) ?? []).slice(-MAX_PENDING_SENDS);
      if (kept.length) store.set(conversation, kept); else store.delete(conversation);
    },
  };
}

export type Arrivals = { skew?: number; at: Record<string, number>; live?: Record<string, boolean> };

export const MAX_ARRIVALS = 400;

const ARRIVAL_KEY = /^[rs]:\d+$/;

export function validArrivals(raw: unknown): Arrivals | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const { skew, at } = raw as Record<string, unknown>;
  const times: Record<string, number> = {};
  if (at && typeof at === "object" && !Array.isArray(at)) {
    const entries = Object.entries(at as Record<string, unknown>)
      .flatMap(([key, value]) => ARRIVAL_KEY.test(key) && finite(value) !== undefined ? [[key, value as number] as const] : [])
      .sort(([, a], [, b]) => a - b)
      .slice(-MAX_ARRIVALS);
    for (const [key, value] of entries) times[key] = value;
  }
  const lead = finite(skew);
  if (!Object.keys(times).length && lead === undefined) return undefined;
  const marks: Record<string, boolean> = {};
  const live = (raw as Record<string, unknown>).live;
  if (live && typeof live === "object" && !Array.isArray(live)) {
    for (const [key, value] of Object.entries(live as Record<string, unknown>)) if (key in times && key.startsWith("r:") && typeof value === "boolean") marks[key] = value;
  }
  return { ...(lead === undefined ? {} : { skew: lead }), at: times, ...(Object.keys(marks).length ? { live: marks } : {}) };
}

export function arrivalStore(storage: StorageLike | undefined): {
  load(): Map<string, Arrivals>;
  save(conversation: string, arrivals: Arrivals | undefined): void;
} {
  const store = new ConversationStore(storage, "arrivals", validArrivals);
  return {
    load: () => store.entries(),
    save: (conversation, arrivals) => {
      const valid = arrivals && validArrivals(arrivals);
      if (valid) store.set(conversation, valid); else store.delete(conversation);
    },
  };
}

export function readMarkStore(storage: StorageLike | undefined): {
  load(): Map<string, number>;
  save(conversation: string, mark: number): void;
} {
  const store = new ConversationStore(storage, "read", (raw) => typeof raw === "number" && Number.isSafeInteger(raw) && raw >= 0 ? raw : undefined);
  return {
    load: () => store.entries(),
    save: (conversation, mark) => { store.set(conversation, mark); },
  };
}

const LIVENESS = new Set(["live", "stale_metadata", "missing_endpoint"]);

export function validCachedSession(raw: unknown): HubSession | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const row = raw as Record<string, unknown>;
  const text = (key: string) => (typeof row[key] === "string" ? (row[key] as string) : undefined);
  const name = text("name");
  if (row.worker_host) return undefined;
  const supervisor = text("supervisor");
  const liveness = text("liveness");
  if (!name || supervisor === undefined || !liveness || !LIVENESS.has(liveness)) return undefined;
  if (!Array.isArray(row.workers) || !row.workers.every((worker) => typeof worker === "string")) return undefined;
  const session: HubSession = { name, supervisor, workers: [...(row.workers as string[])], liveness: liveness as HubSession["liveness"] };
  for (const key of ["project_dir", "epic_id", "last_activity_at", "last_activity", "started_at", "cloud_project_id", "database_id", "feed_project_id", "mcp_version", "mcp_loaded_at", "installed_version", "installed_at"] as const) {
    const value = text(key);
    if (value !== undefined) session[key] = value;
  }
  if (typeof row.notification_head === "number" && Number.isSafeInteger(row.notification_head)) session.notification_head = row.notification_head;
  if (typeof row.ws_port === "number" && Number.isInteger(row.ws_port)) session.ws_port = row.ws_port;
  if (row.dormant === true) session.dormant = true;
  if (row.standby === true) session.standby = true;
  if (row.supervisor_build && typeof row.supervisor_build === "object") {
    const { state, version } = row.supervisor_build as Record<string, unknown>;
    if (state === "current" || state === "restart_needed" || state === "unverified" || state === "updating") {
      session.supervisor_build = { state, ...(typeof version === "string" ? { version } : {}) };
    }
  }
  if (row.crown && typeof row.crown === "object") {
    const { holder, machine, renewed_at, passes_at, held_by_session } = row.crown as Record<string, unknown>;
    if (typeof holder === "string" && typeof machine === "string" && typeof renewed_at === "string" && typeof passes_at === "string" && typeof held_by_session === "boolean") {
      session.crown = { holder, machine, renewed_at, passes_at, held_by_session };
    }
  }
  return session;
}

export function catalogCacheStore(storage: StorageLike | undefined): {
  load(machineId: string): HubSession[] | undefined;
  save(machineId: string, sessions: readonly HubSession[]): void;
} {
  const store = new ConversationStore<HubSession[]>(
    storage,
    "catalog",
    (raw) => {
      if (!Array.isArray(raw)) return undefined;
      const rows = raw.map(validCachedSession);
      return rows.every((row) => row !== undefined) ? (rows as HubSession[]) : undefined;
    },
    { maxConversations: 20, maxValueChars: 64_000 },
  );
  const key = (machineId: string) => `${machineId}:catalog-owners`;
  return {
    load: (machineId) => store.get(key(machineId)),
    save: (machineId, sessions) => {
      const rows = sessions.map(validCachedSession).filter((row): row is HubSession => row !== undefined);
      if (rows.length) store.set(key(machineId), rows);
      else store.delete(key(machineId));
    },
  };
}
