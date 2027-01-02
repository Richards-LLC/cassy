import { MAX_PENDING_SENDS, validPendingSend, type PendingSend } from "./conversation-store";
import { RECEIPT_TIMEOUT_MS } from "./conversation-history";
import type { HubSession, MessageQueued, OperatorReply, StoredMachine } from "./types";

export type DeliveryScope = { hub: string; database_id: string; baseUrl: string; device: string; session: string; preview?: HubSession };
export type CredentialFence = { credentialId: string; generation: number };
export const DELIVERY_DB = "cas-commander-delivery-v2";
export const scopeKey = (scope: DeliveryScope): string => JSON.stringify([scope.hub, scope.database_id, scope.baseUrl, scope.device, scope.session]);
export function deliveryScope(machine: StoredMachine, session: string, database_id = session): DeliveryScope {
  return { hub: machine.id, database_id, baseUrl: machine.baseUrl, device: machine.deviceId, session };
}
export function credentialFence(machine: StoredMachine): CredentialFence {
  return { credentialId: machine.credentialId, generation: (machine as StoredMachine & { credentialGeneration?: number }).credentialGeneration ?? 0 };
}
export type JournalWrite = "kept" | "full" | "too-long" | "blocked" | "not-saved";
const MAX_PENDING_CHARS = 64_000;
export type JournalReceipt = MessageQueued & { sentAt: number };
export type JournalSend = { key: ItemKey; scope: DeliveryScope; send?: PendingSend; receipt?: JournalReceipt; revision: number; updatedAt: number; flight?: CredentialFence; owner?: string; claim?: string };
export type StoredReply = { key: ItemKey; scope: DeliveryScope; reply: OperatorReply; persistedAt: number };
type ReplyWrite = { scope: DeliveryScope; reply: OperatorReply; fence: CredentialFence; done: (saved: boolean) => void };
type ItemKey = [string, string, string | number];
type Removal = { key: string; fence?: CredentialFence; removedThrough: Record<string, number> };
const itemKey = (scope: DeliveryScope, id: string | number): ItemKey => [scope.hub, scope.database_id, id];
const matchesKey = (key: unknown, scope: DeliveryScope, id: string | number) =>
  Array.isArray(key) && key.length === 3 && key[0] === scope.hub && key[1] === scope.database_id && key[2] === id;
const fenced = (row: Removal | undefined, fence: CredentialFence) => row?.fence?.credentialId === fence.credentialId;
const sameFence = (a: CredentialFence, b: CredentialFence) => a.credentialId === b.credentialId && a.generation === b.generation;

export const REPLY_WRITE_BATCH = 400;
const RETENTION_MS = 90 * 24 * 60 * 60 * 1_000;
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const finiteTime = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value >= 0;
const boundedText = (value: unknown, limit = 64_000): value is string => typeof value === "string" && value.length <= limit;
function validScope(value: unknown): value is DeliveryScope {
  return object(value) && ["hub", "database_id", "baseUrl", "device", "session"].every(key => boundedText(value[key], 2_000) && Boolean(value[key]));
}
function validFence(value: unknown): value is CredentialFence {
  return object(value) && boundedText(value.credentialId, 2_000) && Boolean(value.credentialId)
    && Number.isSafeInteger(value.generation) && (value.generation as number) >= 0;
}
function validSendRow(value: unknown): value is JournalSend {
  return object(value) && validScope(value.scope) && Array.isArray(value.key) && matchesKey(value.key, value.scope, value.key[2])
    && Number.isSafeInteger(value.revision) && (value.revision as number) > 0 && finiteTime(value.updatedAt)
    && (value.flight === undefined || validFence(value.flight)) && (value.owner === undefined || boundedText(value.owner, 2_000))
    && (value.claim === undefined || (boundedText(value.claim, 2_000) && Boolean(value.claim)))
    && (value.send === undefined || (Boolean(validPendingSend(value.send)) && matchesKey(value.key, value.scope, (value.send as PendingSend).id)))
    && (value.receipt === undefined || (validReceipt(value.receipt) && matchesKey(value.key, value.scope, value.receipt.client_ref!)));
}
function validReceipt(value: unknown): value is JournalReceipt {
  return object(value) && boundedText(value.client_ref, 2_000) && Boolean(value.client_ref)
    && Number.isSafeInteger(value.notification_id) && (value.notification_id as number) > 0
    && boundedText(value.target, 2_000) && Boolean(value.target) && typeof value.stamped === "boolean"
    && finiteTime(value.sentAt) && (value.device_label === undefined || boundedText(value.device_label, 2_000))
    && (value.operator_label === undefined || boundedText(value.operator_label, 2_000));
}
function normalizedReply(value: unknown): OperatorReply | undefined {
  if (!object(value) || (value.notice !== undefined && value.notice !== null) || !Number.isSafeInteger(value.notification_id) || (value.notification_id as number) <= 0
    || !(value.reply_to === null || (Number.isSafeInteger(value.reply_to) && (value.reply_to as number) > 0))
    || typeof value.message !== "string" || typeof value.summary !== "string" || !boundedText(value.device_id, 2_000)) return undefined;
  const ids = value.answered_ids ?? [];
  if (!Array.isArray(ids) || ids.some(id => !Number.isSafeInteger(id) || id <= 0 || id === value.reply_to)) return undefined;
  const kind = value.kind ?? "answer";
  if (!["answer", "status", "receipt", "ask", "blocker", "secret", "progress"].includes(kind as string)) return undefined;
  const attachments = value.attachments ?? [];
  if (!Array.isArray(attachments) || attachments.some(a => !object(a)
    || !["artifact_id", "name", "mime", "sha256"].every(key => boundedText(a[key], 2_000))
    || !Number.isSafeInteger(a.size_bytes) || (a.size_bytes as number) < 0)) return undefined;
  if (value.options !== undefined && (!Array.isArray(value.options) || value.options.some(option => !boundedText(option)))) return undefined;
  const operatorLabel = value.operator_label ?? undefined;
  if (operatorLabel !== undefined && !boundedText(operatorLabel, 2_000)) return undefined;
  if (value.reply_to_session !== undefined && value.reply_to_session !== null && !boundedText(value.reply_to_session, 2_000)) return undefined;
  const reply: OperatorReply = {
    notification_id: value.notification_id as number, reply_to: value.reply_to as number | null,
    ...(ids.length ? { answered_ids: [...ids] } : {}),
    message: value.message, summary: value.summary, device_id: value.device_id, kind: kind as OperatorReply["kind"],
    attachments: attachments.map(a => ({ artifact_id: a.artifact_id, name: a.name, mime: a.mime, size_bytes: a.size_bytes, sha256: a.sha256 })),
    ...(operatorLabel === undefined ? {} : { operator_label: operatorLabel as string }),
    ...(value.options === undefined || !(value.options as string[]).length ? {} : { options: value.options as string[] }),
    ...(value.reply_to_session === undefined || value.reply_to_session === null ? {} : { reply_to_session: value.reply_to_session as string }),
  };
  return reply;
}
function validReplyRow(value: unknown): value is StoredReply {
  return object(value) && validScope(value.scope) && finiteTime(value.persistedAt)
    && Boolean(normalizedReply(value.reply)) && matchesKey(value.key, value.scope, (value.reply as OperatorReply).notification_id);
}
function survivingRows<T extends { key: ItemKey }>(store: IDBObjectStore, rows: unknown[], valid: (row: unknown) => row is T, stamp: (row: T) => number, now: number): T[] {
  return rows.filter((row): row is T => {
    if (valid(row) && now - stamp(row) <= RETENTION_MS) return true;
    if (object(row) && row.key !== undefined) store.delete(row.key as IDBValidKey);
    return false;
  });
}

export class CommanderJournal {
  private readonly owner = crypto.randomUUID();
  private readonly observed = new Map<string, number>();
  private readonly wireClaims = new Map<string, JournalSend[]>();
  private readonly channel: BroadcastChannel | undefined;
  private readonly replyWrites: ReplyWrite[] = [];
  private writingReplies = false;
  storageFailure: string | undefined;
  onChange?: () => void;
  constructor(
    private readonly factory: IDBFactory | undefined,
    private readonly current: (scope: DeliveryScope) => Promise<CredentialFence | undefined>,
    private readonly now: () => number = Date.now,
    broadcast = true,
  ) {
    this.channel = broadcast && typeof BroadcastChannel !== "undefined" ? new BroadcastChannel(DELIVERY_DB) : undefined;
    if (this.channel) this.channel.onmessage = () => this.onChange?.();
  }
  close(): void { this.channel?.close(); this.wireClaims.clear(); }
  private changed(): void { this.channel?.postMessage("changed"); }
  private open(): Promise<IDBDatabase> {
    return new Promise((resolve, reject) => {
      if (!this.factory) { reject(new Error("Browser storage is unavailable.")); return; }
      const request = this.factory.open(DELIVERY_DB, 1);
      let settled = false;
      // IndexedDB events may wait behind rendering or another tab's writer.
      // Elapsed main-thread time does not prove a failed durable write.
      request.onblocked = () => { settled = true; reject(new Error("Browser storage upgrade is blocked by another tab.")); };
      request.onupgradeneeded = () => {
        this.factory!.deleteDatabase("cas-commander-delivery-v1");
        for (const name of ["sends", "replies", "removals"]) request.result.createObjectStore(name, { keyPath: "key" });
      };
      request.onsuccess = () => {
        if (settled) { request.result.close(); return; }
        settled = true;
        resolve(request.result);
      };
      request.onerror = () => { settled = true; reject(request.error); };
    });
  }
  private async transaction<T>(names: string[], mode: IDBTransactionMode, run: (tx: IDBTransaction, result: (value: T) => void) => void): Promise<T> {
    const db = await this.open();
    return new Promise((resolve, reject) => {
      let tx: IDBTransaction;
      try { tx = db.transaction(names, mode, mode === "readwrite" ? { durability: "strict" } : undefined); }
      catch (error) { db.close(); reject(error); return; }
      let value: T;
      const cleanup = () => { db.close(); };
      tx.oncomplete = () => { cleanup(); resolve(value!); };
      tx.onabort = () => { cleanup(); reject(tx.error ?? new Error("Browser storage transaction was cancelled.")); };
      tx.onerror = () => { /* onabort is the authoritative failed commit */ };
      try { run(tx, (next) => { value = next; }); } catch (error) { tx.abort(); cleanup(); reject(error); }
    });
  }
  async read(scope: DeliveryScope): Promise<{ sends: PendingSend[]; replies: StoredReply[]; receipts: JournalReceipt[] }> {
    if (!validScope(scope)) return { sends: [], replies: [], receipts: [] };
    return this.transaction<{ sends: PendingSend[]; replies: StoredReply[]; receipts: JournalReceipt[] }>(["sends", "replies"], "readwrite", (tx, done) => {
      const sendStore = tx.objectStore("sends"), replyStore = tx.objectStore("replies");
      const sends = sendStore.getAll(), replies = replyStore.getAll();
      let pending: PendingSend[] = [], stored: StoredReply[] = [], receipts: JournalReceipt[] = [];
      sends.onsuccess = () => {
        for (const row of survivingRows(sendStore, sends.result, validSendRow, row => row.updatedAt, this.now())) {
          if (scopeKey(row.scope) !== scopeKey(scope)) continue;
          this.observed.set(JSON.stringify(row.key), row.revision);
          if (row.receipt) receipts.push(row.receipt);
          else if (row.send) pending.push(validPendingSend(row.send)!);
        }
        pending.sort((a, b) => a.at - b.at); done({ sends: pending, replies: stored, receipts });
      };
      replies.onsuccess = () => {
        stored = survivingRows(replyStore, replies.result, validReplyRow, row => row.persistedAt, this.now())
          .filter(row => scopeKey(row.scope) === scopeKey(scope)).map(row => ({ ...row, reply: normalizedReply(row.reply)! }));
        done({ sends: pending, replies: stored, receipts });
      };
    });
  }
  async scopes(machine: StoredMachine): Promise<DeliveryScope[]> {
    return this.transaction<DeliveryScope[]>(["sends", "replies"], "readwrite", (tx, done) => {
      const scopes = new Map<string, { scope: DeliveryScope; at: number }>();
      for (const name of ["sends", "replies"]) {
        const store = tx.objectStore(name), all = store.getAll();
        all.onsuccess = () => {
          const rows = name === "sends"
            ? survivingRows(store, all.result, validSendRow, row => row.updatedAt, this.now())
            : survivingRows(store, all.result, validReplyRow, row => row.persistedAt, this.now());
          for (const row of rows) {
            const { scope } = row;
            if (scope.hub !== machine.id || scope.baseUrl !== machine.baseUrl || scope.device !== machine.deviceId) continue;
            if (!("reply" in row) && !row.send && !row.receipt) continue;
            const key = scopeKey(scope), at = "reply" in row ? row.persistedAt : row.updatedAt;
            if ((scopes.get(key)?.at ?? -1) < at) scopes.set(key, { scope, at });
          }
          done([...scopes.values()].sort((a, b) => b.at - a.at).map(row => row.scope));
        };
      }
    });
  }
  /** The queue limits apply only to new sends. A kept send may grow past them while it
   * settles, and it is never dropped to make room: the new send is refused as "full", and nothing in the call is written. */
  async reconcile(scope: DeliveryScope, before: PendingSend[], after: PendingSend[], fence: CredentialFence, alreadyAccepted = false): Promise<JournalWrite> {
    this.storageFailure = undefined;
    if (!validScope(scope)) return "not-saved";
    if (after.some((send) => !validPendingSend(send))) return "too-long";
    const prior = new Map(before.map((send) => [send.id, send]));
    const next = new Map(after.map((send) => [send.id, send]));
    const changes = [...new Set([...prior.keys(), ...next.keys()])].filter((id) => JSON.stringify(prior.get(id)) !== JSON.stringify(next.get(id)));
    const committedVersions = new Map<string, number>();
    const clearedClaims = new Set<string>();
    let rejected = false, refused: "full" | "too-long" | undefined;
    try {
      await this.transaction<void>(["sends", "removals"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("removals").get(scope.hub);
        blocked.onsuccess = () => {
          if (fenced(blocked.result, fence)) { rejected = true; return; }
          const store = tx.objectStore("sends");
          const all = store.getAll();
          all.onsuccess = () => {
            const records = new Map(survivingRows(store, all.result, validSendRow, row => row.updatedAt, this.now()).map(row => [JSON.stringify(row.key), row]));
            for (const id of changes) {
              const key = itemKey(scope, id);
              const row = records.get(JSON.stringify(key));
              if (row?.receipt || (row && !row.send)) continue;
              if (row && row.revision !== this.observed.get(JSON.stringify(key))) continue;
              if (!row && prior.has(id)) continue;
              if (!prior.has(id) && row) continue;
              const send = next.get(id);
              if (send && row?.owner && row.owner !== this.owner) continue;
              if (row?.send?.state === "held" && (send?.state === "sending" || send?.state === "unconfirmed")) continue;
              if (send?.state === "held" && row?.send?.state !== "held" && row !== undefined) continue;
              if (!row && send && !alreadyAccepted) {
                if (JSON.stringify([send]).length > MAX_PENDING_CHARS) { refused = "too-long"; return; }
                const queue = [...records.values()].flatMap(kept => kept.send && scopeKey(kept.scope) === scopeKey(scope) ? [kept.send] : []);
                if (queue.length >= MAX_PENDING_SENDS || JSON.stringify([...queue, send]).length > MAX_PENDING_CHARS) { refused = "full"; return; }
              }
              const revision = (row?.revision ?? 0) + 1;
              const updated = { key, scope, ...(send ? { send } : {}), revision, updatedAt: this.now(), ...(row?.flight ? { flight: row.flight, owner: row.owner, ...(row.claim ? { claim: row.claim } : {}) } : {}) } satisfies JournalSend;
              if (!send) clearedClaims.add(JSON.stringify(key));
              records.set(JSON.stringify(key), updated);
              committedVersions.set(JSON.stringify(key), revision);
            }
            for (const key of committedVersions.keys()) store.put(records.get(key)!);
            const rows = [...records.values()].sort((a, b) => b.updatedAt - a.updatedAt
              || Number(committedVersions.has(JSON.stringify(b.key))) - Number(committedVersions.has(JSON.stringify(a.key))));
            for (const [index, row] of rows.entries()) {
              if ((index >= 2_000 && !row.send) || this.now() - row.updatedAt > 90 * 24 * 60 * 60 * 1_000) store.delete(row.key);
            }
          };
        };
      });
      if (refused) return refused;
      for (const key of clearedClaims) this.wireClaims.delete(key);
      for (const [key, revision] of committedVersions) this.observed.set(key, revision);
      if (committedVersions.size) this.changed();
      return rejected ? "blocked" : "kept";
    } catch (error) {
      this.storageFailure = error instanceof DOMException ? error.name : error instanceof Error ? error.message : String(error);
      return "not-saved";
    }
  }
  async readmit(scope: DeliveryScope, fence: CredentialFence): Promise<boolean> {
    if (!validScope(scope)) return false;
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return false;
    let cleared = false;
    try {
      await this.transaction<void>(["removals"], "readwrite", (tx, done) => {
        done(undefined);
        const store = tx.objectStore("removals"), key = scope.hub, get = store.get(key);
        get.onsuccess = () => { if (fenced(get.result, fence)) { store.put({ ...get.result, fence: undefined }); cleared = true; } };
      });
    } catch { return false; }
    if (cleared) this.changed();
    return cleared;
  }
  async acknowledge(scope: DeliveryScope, receipt: MessageQueued, fence: CredentialFence): Promise<boolean> {
    if (!validScope(scope) || !receipt.client_ref) return false;
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return false;
    const key = itemKey(scope, receipt.client_ref);
    let committed = false, modified = false;
    try {
      await this.transaction<void>(["sends", "removals"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("removals").get(scope.hub);
        blocked.onsuccess = () => {
          if (fenced(blocked.result, fence)) return;
          const store = tx.objectStore("sends"), get = store.get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (!row || (!row.send && !row.flight) || (row.send && row.send.target !== receipt.target)) return;
            const saved = { client_ref: receipt.client_ref, notification_id: receipt.notification_id, target: receipt.target,
              stamped: receipt.stamped, sentAt: row.send?.sentAt ?? row.receipt?.sentAt ?? this.now(),
              ...(receipt.device_label === undefined ? {} : { device_label: receipt.device_label }),
              ...(receipt.operator_label === undefined ? {} : { operator_label: receipt.operator_label }) };
            if (!validReceipt(saved)) return;
            if (row.receipt) { committed = row.receipt.notification_id === receipt.notification_id; return; }
            store.put({ ...row, send: undefined, receipt: saved, revision: row.revision + 1, updatedAt: this.now() });
            committed = true; modified = true;
          };
        };
      });
      if (committed) this.wireClaims.delete(JSON.stringify(key));
      if (modified) this.changed();
      return committed;
    } catch { return false; }
  }
  async retry(scope: DeliveryScope, id: string, fence: CredentialFence, expected: Pick<PendingSend, "target" | "text" | "replyTo">): Promise<"kept" | "delivered" | "not-saved"> {
    if (!validScope(scope)) return "not-saved";
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return "not-saved";
    const key = itemKey(scope, id);
    let result: "kept" | "delivered" | "not-saved" = "not-saved", revision: number | undefined;
    try {
      await this.transaction<void>(["sends", "removals"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("removals").get(scope.hub);
        blocked.onsuccess = () => {
          if (fenced(blocked.result, fence)) return;
          const store = tx.objectStore("sends"), get = store.get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (row?.receipt) { result = "delivered"; return; }
            if (!row?.send || row.send.state === "held" || row.revision !== this.observed.get(JSON.stringify(key))) return;
            if (row.send.state === "sending" && row.send.sentAt !== undefined && this.now() < row.send.sentAt + RECEIPT_TIMEOUT_MS) return;
            if (row.send.target !== expected.target || row.send.text !== expected.text || row.send.replyTo !== expected.replyTo) return;
            const send = { ...row.send, state: "held" as const, at: this.now(), heldAt: this.now(), sentAt: undefined, error: undefined };
            revision = row.revision + 1;
            store.put({ key, scope, send, revision, updatedAt: this.now() } satisfies JournalSend);
            result = "kept";
          };
        };
      });
      if (revision !== undefined) { this.observed.set(JSON.stringify(key), revision); this.changed(); }
      return result;
    } catch { return "not-saved"; }
  }
  /** Only "kept" proves the durable transfer; on any other result the caller must keep the originals. */
  async importLegacy(scope: DeliveryScope, sends: PendingSend[], fence: CredentialFence): Promise<JournalWrite> {
    return this.reconcile(scope, [], sends.map(send => ({
      ...send, state: send.state === "sending" ? "unconfirmed" : send.state,
    })), fence, true);
  }
  async cancel(scope: DeliveryScope, id: string): Promise<boolean> {
    if (!validScope(scope)) return false;
    const key = itemKey(scope, id);
    let cancelled = false;
    await this.transaction<void>(["sends"], "readwrite", (tx, done) => {
      done(undefined);
      const store = tx.objectStore("sends");
      const get = store.get(key);
      get.onsuccess = () => {
        const row = validSendRow(get.result) ? get.result : undefined;
        if (row?.send?.state !== "held") return;
        store.put({ ...row, send: undefined, revision: row.revision + 1, updatedAt: this.now() });
        cancelled = true;
      };
    });
    if (cancelled) { this.wireClaims.delete(JSON.stringify(key)); this.changed(); }
    return cancelled;
  }
  async dispatch(scope: DeliveryScope, id: string, fence: CredentialFence, write: () => boolean): Promise<"written" | "waiting" | "unconfirmed" | "expired" | "stale" | "not-saved"> {
    if (!validScope(scope)) return "stale";
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return "stale";
    const key = itemKey(scope, id);
    let claimed: JournalSend | undefined;
    let expired = false;
    try {
      await this.transaction<void>(["sends", "removals"], "readwrite", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("removals").get(scope.hub);
        block.onsuccess = () => {
          if (fenced(block.result, fence)) return;
          const store = tx.objectStore("sends");
          const get = store.get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (row?.receipt || row?.send?.state !== "held") return;
            if (this.now() - (row.send.heldAt ?? row.send.at) >= 120_000) {
              expired = true;
              store.put({ ...row, revision: row.revision + 1, send: { ...row.send, state: "error", error: "This message was not sent before its wait expired. Retry to send it." } });
              return;
            }
            claimed = { ...row, revision: row.revision + 1, updatedAt: this.now(), flight: fence, owner: this.owner, claim: crypto.randomUUID(), send: { ...row.send, state: "sending", sentAt: this.now() } };
            store.put(claimed);
          };
        };
      });
    } catch { return "not-saved"; }
    if (!claimed) { if (expired) this.changed(); return expired ? "expired" : "unconfirmed"; }
    this.observed.set(JSON.stringify(key), claimed.revision);
    const latest = await this.current(scope);
    if (!latest || !sameFence(latest, fence)) { this.changed(); return "stale"; }
    let sent: boolean | undefined;
    try {
      sent = await this.transaction<boolean | undefined>(["sends", "removals"], "readonly", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("removals").get(scope.hub);
        block.onsuccess = () => {
          if (fenced(block.result, fence)) return;
          const get = tx.objectStore("sends").get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (!row?.send || row.receipt || row.owner !== this.owner || !row.flight || !sameFence(row.flight, fence)
              || row.claim !== claimed!.claim
              || row.send.target !== claimed!.send!.target || row.send.text !== claimed!.send!.text
              || row.send.replyTo !== claimed!.send!.replyTo) return;
            const attempts = this.wireClaims.get(JSON.stringify(key)) ?? [];
            attempts.push(claimed!);
            this.wireClaims.set(JSON.stringify(key), attempts);
            let outcome: boolean | undefined;
            try { outcome = write(); } catch {  }
            if (outcome === false) {
              const index = attempts.indexOf(claimed!);
              if (index >= 0) attempts.splice(index, 1);
              if (!attempts.length) this.wireClaims.delete(JSON.stringify(key));
            }
            done(outcome);
          };
        };
      });
    } catch { this.changed(); return "unconfirmed"; }
    if (sent === undefined) { this.changed(); return "unconfirmed"; }
    if (sent) { this.changed(); return "written"; }
    const reset = await this.settleClaim(claimed, fence, { ...claimed.send!, state: "held", sentAt: undefined });
    return reset === "kept" ? "waiting" : reset === "stale" ? "unconfirmed" : "not-saved";
  }
  async refuse(scope: DeliveryScope, id: string, fence: CredentialFence, detail: string, retryable: boolean): Promise<"held" | "refused" | "stale" | "not-saved"> {
    if (!validScope(scope)) return "stale";
    const key = itemKey(scope, id), attempts = this.wireClaims.get(JSON.stringify(key));
    const claimed = attempts?.shift();
    if (!attempts?.length) this.wireClaims.delete(JSON.stringify(key));
    if (!claimed?.send) return "stale";
    try {
      const accepted = await this.current(scope);
      if (!accepted || !sameFence(accepted, fence)) return "stale";
      const send: PendingSend = retryable
        ? { ...claimed.send, state: "held", sentAt: undefined }
        : { ...claimed.send, state: "error", error: detail };
      const result = await this.settleClaim(claimed, fence, send);
      return result === "kept" ? retryable ? "held" : "refused" : result;
    } catch { return "not-saved"; }
  }
  private async settleClaim(claimed: JournalSend, fence: CredentialFence, send: PendingSend): Promise<"kept" | "stale" | "not-saved"> {
    const { key, scope } = claimed;
    let revision: number | undefined;
    try {
      await this.transaction<void>(["sends", "removals"], "readwrite", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("removals").get(scope.hub);
        block.onsuccess = () => {
          if (fenced(block.result, fence)) return;
          const store = tx.objectStore("sends"), get = store.get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (!row?.send || row.receipt || row.owner !== this.owner || row.claim !== claimed!.claim
              || !row.flight || !sameFence(row.flight, fence)
              || row.send.target !== claimed!.send!.target || row.send.text !== claimed!.send!.text
              || row.send.replyTo !== claimed!.send!.replyTo) return;
            revision = row.revision + 1;
            store.put({ key, scope, revision, updatedAt: this.now(),
              send } satisfies JournalSend);
          };
        };
      });
    } catch { this.changed(); return "not-saved"; }
    if (revision !== undefined) this.observed.set(JSON.stringify(key), revision);
    this.changed();
    return revision === undefined ? "stale" : "kept";
  }
  async persistReply(scope: DeliveryScope, reply: OperatorReply, fence: CredentialFence): Promise<boolean> {
    if (!validScope(scope)) return false;
    const normalized = normalizedReply(reply);
    if (!normalized) return false;
    return new Promise(resolve => {
      this.replyWrites.push({ scope, reply: normalized, fence, done: resolve });
      if (!this.writingReplies) {
        this.writingReplies = true;
        queueMicrotask(() => { void this.flushReplyWrites(); });
      }
    });
  }
  private async flushReplyWrites(): Promise<void> {
    try {
      while (this.replyWrites.length) {
        const groups = new Map<string, ReplyWrite[]>();
        for (const write of this.replyWrites.splice(0, REPLY_WRITE_BATCH)) {
          const key = JSON.stringify([scopeKey(write.scope), write.fence.credentialId, write.fence.generation]);
          const group = groups.get(key) ?? [];
          group.push(write); groups.set(key, group);
        }
        for (const writes of groups.values()) {
          let saved: boolean[] = [];
          try { saved = await this.commitReplies(writes); } catch {  }
          writes.forEach((write, index) => write.done(saved[index] === true));
        }
      }
    } finally { this.writingReplies = false; }
  }
  private async commitReplies(writes: ReplyWrite[]): Promise<boolean[]> {
    const { scope, fence } = writes[0];
    const saved = writes.map(() => false);
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return saved;
    await this.transaction<void>(["replies", "removals"], "readwrite", (tx, done) => {
      done(undefined);
      const blocked = tx.objectStore("removals").get(scope.hub);
      blocked.onsuccess = () => {
        if (fenced(blocked.result, fence)) return;
        const store = tx.objectStore("replies");
        const through = (blocked.result as Removal | undefined)?.removedThrough[scope.database_id] ?? 0;
        const pending = new Map<number, OperatorReply>();
        writes.forEach(({ reply }, index) => {
          const id = reply.notification_id;
          if (id <= through) return;
          const key = itemKey(scope, id);
          const get = store.get(key);
          get.onsuccess = () => {
            const row = get.result;
            if (row && (!validReplyRow(row) || scopeKey(row.scope) !== scopeKey(scope))) return;
            const previous = pending.get(id) ?? normalizedReply(row?.reply);
            if (previous && JSON.stringify(previous) !== JSON.stringify(reply)) return;
            if (!pending.has(id) && (!row || this.now() - row.persistedAt > RETENTION_MS)) {
              store.put({ key, scope, reply, persistedAt: this.now() } satisfies StoredReply);
              pending.set(id, reply);
            }
            saved[index] = true;
          };
        });
      };
    });
    if (saved.some(Boolean)) this.changed();
    return saved;
  }
  async removedThrough(hub: string): Promise<Record<string, number>> {
    return this.transaction(["removals"], "readonly", (tx, done) => {
      const get = tx.objectStore("removals").get(hub);
      get.onsuccess = () => done(get.result?.removedThrough ?? {});
    });
  }
  async purge(hub: string, fence: CredentialFence, heads: Record<string, number> = {}): Promise<void> {
    for (const [key, attempts] of this.wireClaims) if (attempts[0]?.scope.hub === hub) this.wireClaims.delete(key);
    await this.transaction<void>(["sends", "replies", "removals"], "readwrite", (tx, done) => {
      const removals = tx.objectStore("removals");
      const get = removals.get(hub);
      get.onsuccess = () => {
        const removedThrough: Record<string, number> = get.result?.removedThrough ?? {};
        const advance = (db: string, id: number) => { removedThrough[db] = Math.max(removedThrough[db] ?? 0, id); };
        for (const [db, id] of Object.entries(heads)) advance(db, id);
        for (const name of ["sends", "replies"]) {
          const store = tx.objectStore(name);
          const all = store.getAll();
          all.onsuccess = () => {
            for (const row of all.result as (JournalSend | StoredReply)[]) {
              if (row.scope?.hub !== hub) continue;
              advance(row.scope.database_id, "reply" in row ? row.reply.notification_id : row.receipt?.notification_id ?? 0);
              store.delete(row.key);
            }
            if (name === "replies") removals.put({ key: hub, fence, removedThrough } satisfies Removal);
          };
        }
        done(undefined);
      };
    });
    this.changed();
  }
}
