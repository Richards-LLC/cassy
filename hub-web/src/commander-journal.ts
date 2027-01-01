import { MAX_PENDING_SENDS, validPendingSend, type PendingSend } from "./conversation-store";
import { RECEIPT_TIMEOUT_MS } from "./conversation-history";
import type { HubSession, MessageQueued, OperatorReply, StoredMachine } from "./types";

export type DeliveryScope = { hub: string; baseUrl: string; device: string; session: string; accountState?: "unenrolled" | "unsupported"; project?: ProjectIdentity };
/** Notification numbers belong to a database. The folder is only a hint for pre-identity history. */
export type ProjectIdentity = { checkout?: string; folder?: string; feed?: string };
type ProjectRow = Pick<HubSession, "project_dir" | "operator_project_id" | "operator_checkout_id" | "cloud_project_id" | "started_at">;
export function projectOf(row?: ProjectRow): ProjectIdentity | undefined {
  if (!row) return undefined;
  const checkout = row.operator_checkout_id, folder = row.project_dir;
  const feed = row.operator_project_id ?? (checkout ? undefined : row.cloud_project_id);
  return checkout || folder || feed ? { checkout, folder, feed } : undefined;
}
export const projectKey = (project?: ProjectIdentity): string =>
  project?.checkout ? JSON.stringify([project.checkout, project.feed]) : "";

export function classifyTurn(owner?: ProjectIdentity, source?: ProjectIdentity): "current" | "earlier" | "unrelated" {
  if (!source) return "earlier";
  if (!owner) return "unrelated";
  if (source.checkout && owner.checkout) {
    if (source.checkout !== owner.checkout) return "unrelated";
    return source.feed === owner.feed ? "current" : "earlier";
  }
  // A legacy feed or folder can relate history, never assign its numbers.
  const related = source.feed && owner.feed ? source.feed === owner.feed : source.folder && source.folder === owner.folder;
  return related ? "earlier" : "unrelated";
}

export function sameConversation(a: ProjectRow, b: ProjectRow): boolean {
  return classifyTurn(projectOf(a), projectOf(b)) === "current";
}
export type CredentialFence = { credentialId: string; generation: number };
export const DELIVERY_DB = "cas-commander-delivery-v1";
export const scopeKey = (scope: DeliveryScope): string => JSON.stringify([scope.hub, scope.baseUrl, scope.device, scope.session]);
// Version-one clients delete any reply over 64,000 characters on every read. Keep their
// database available for sends and existing history, but never expose new rows to that reader.
export const REPLY_DB = "cas-commander-replies-v2";
const replyKey = (scope: DeliveryScope, id: number) => JSON.stringify([scopeKey(scope), projectKey(scope.project), id]);
export function deliveryScope(machine: StoredMachine, session: string, project?: ProjectIdentity): DeliveryScope {
  const enrollment = (machine as StoredMachine & { accountEnrollment?: { state?: unknown } }).accountEnrollment;
  const accountState = enrollment === undefined || enrollment.state === "unenrolled" ? "unenrolled" : "unsupported";
  return { hub: machine.id, baseUrl: machine.baseUrl, device: machine.deviceId, session, accountState, ...(project ? { project } : {}) };
}
export function credentialFence(machine: StoredMachine): CredentialFence {
  return { credentialId: machine.credentialId, generation: (machine as StoredMachine & { credentialGeneration?: number }).credentialGeneration ?? 0 };
}
export type JournalReceipt = MessageQueued & { sentAt: number };
export type JournalSend = { key: string; scope: DeliveryScope; send?: PendingSend; receipt?: JournalReceipt; revision: number; updatedAt: number; flight?: CredentialFence; owner?: string; claim?: string };
export type StoredReply = { key: string; scope: DeliveryScope; session?: string; project?: ProjectIdentity; revocationKey?: string; reply: OperatorReply; persistedAt: number;
  /** Not known to come from the project asked for, so its number says nothing about that project's replies. */
  unfiled?: boolean };
type ReplyWrite = { scope: DeliveryScope; reply: OperatorReply; fence: CredentialFence; done: (saved: boolean) => void };
type Block = { key: string; credentialId: string };
const itemKey = (scope: DeliveryScope, id: string | number) => JSON.stringify([scopeKey(scope), id]);
const blockKey = (hub: string, fence: CredentialFence) => JSON.stringify(["revoked", hub, fence.credentialId]);
const sameFence = (a: CredentialFence, b: CredentialFence) => a.credentialId === b.credentialId && a.generation === b.generation;

export const REPLY_WRITE_BATCH = 400;
const RETENTION_MS = 90 * 24 * 60 * 60 * 1_000;
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const finiteTime = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value >= 0;
const boundedText = (value: unknown, limit = 64_000): value is string => typeof value === "string" && value.length <= limit;
const validProject = (value: unknown): value is ProjectIdentity => object(value)
  && (value.folder === undefined || (boundedText(value.folder, 1_000) && Boolean(value.folder)))
  && (value.checkout === undefined || (boundedText(value.checkout, 1_000) && Boolean(value.checkout)))
  && Boolean(value.folder || value.checkout || value.feed)
  && (value.feed === undefined || boundedText(value.feed, 1_000));
function validScope(value: unknown): value is DeliveryScope {
  return object(value) && ["hub", "baseUrl", "device", "session"].every(key => boundedText(value[key], 2_000) && Boolean(value[key]))
    && (value.accountState === undefined || value.accountState === "unenrolled")
    && (value.project === undefined || validProject(value.project));
}
function validFence(value: unknown): value is CredentialFence {
  return object(value) && boundedText(value.credentialId, 2_000) && Boolean(value.credentialId)
    && Number.isSafeInteger(value.generation) && (value.generation as number) >= 0;
}
function validSendRow(value: unknown): value is JournalSend {
  return object(value) && validScope(value.scope) && typeof value.key === "string"
    && Number.isSafeInteger(value.revision) && (value.revision as number) > 0 && finiteTime(value.updatedAt)
    && (value.flight === undefined || validFence(value.flight)) && (value.owner === undefined || boundedText(value.owner, 2_000))
    && (value.claim === undefined || (boundedText(value.claim, 2_000) && Boolean(value.claim)))
    && (value.send === undefined || (Boolean(validPendingSend(value.send)) && value.key === itemKey(value.scope, (value.send as PendingSend).id)))
    && (value.receipt === undefined || (validReceipt(value.receipt) && value.key === itemKey(value.scope, value.receipt.client_ref!)));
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
  return {
    notification_id: value.notification_id as number, reply_to: value.reply_to as number | null,
    ...(ids.length ? { answered_ids: [...ids] } : {}),
    message: value.message, summary: value.summary, device_id: value.device_id, kind: kind as OperatorReply["kind"],
    attachments: attachments.map(a => ({ artifact_id: a.artifact_id, name: a.name, mime: a.mime, size_bytes: a.size_bytes, sha256: a.sha256 })),
    ...(operatorLabel === undefined ? {} : { operator_label: operatorLabel as string }),
    ...(value.options === undefined || !(value.options as string[]).length ? {} : { options: value.options as string[] }),
    ...(value.reply_to_session === undefined || value.reply_to_session === null ? {} : { reply_to_session: value.reply_to_session as string }),
  };
}
function validReplyRow(value: unknown): value is StoredReply {
  return object(value) && validScope(value.scope) && finiteTime(value.persistedAt) && (value.session === undefined || boundedText(value.session, 2_000))
    && (value.project === undefined || validProject(value.project))
    && Boolean(normalizedReply(value.reply))
    && (value.key === replyKey(value.scope, (value.reply as OperatorReply).notification_id)
      || value.key === itemKey(value.scope, (value.reply as OperatorReply).notification_id));
}
function survivingRows<T extends { key: string }>(store: IDBObjectStore, rows: unknown[], valid: (row: unknown) => row is T, stamp: (row: T) => number, now: number): T[] {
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
  private open(database: string): Promise<IDBDatabase> {
    return new Promise((resolve, reject) => {
      if (!this.factory) { reject(new Error("Browser storage is unavailable.")); return; }
      const request = this.factory.open(database, 1);
      let settled = false;
      // IndexedDB events may wait behind rendering or another tab's writer.
      // Elapsed main-thread time does not prove a failed durable write.
      request.onblocked = () => { settled = true; reject(new Error("Browser storage upgrade is blocked by another tab.")); };
      request.onupgradeneeded = () => {
        for (const name of database === REPLY_DB ? ["replies", "blocks"] : ["sends", "replies", "blocks"]) request.result.createObjectStore(name, { keyPath: "key" });
      };
      request.onsuccess = () => {
        if (settled) { request.result.close(); return; }
        settled = true;
        resolve(request.result);
      };
      request.onerror = () => { settled = true; reject(request.error); };
    });
  }
  private async transaction<T>(names: string[], mode: IDBTransactionMode, run: (tx: IDBTransaction, result: (value: T) => void) => void, database = DELIVERY_DB): Promise<T> {
    const db = await this.open(database);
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
  private async records(): Promise<{ sends: JournalSend[]; replies: StoredReply[] }> {
    const sends: JournalSend[] = [], replies: StoredReply[] = [];
    // Old clients can revoke a pairing but can only purge their own database.
    // Apply their revocations before serving any rows from the new one.
    const revoked = new Set<IDBValidKey>();
    for (const database of [DELIVERY_DB, REPLY_DB]) {
      await this.transaction<void>(database === DELIVERY_DB ? ["sends", "replies", "blocks"] : ["replies"], "readwrite", tx => {
        if (database === DELIVERY_DB) {
          const blocks = tx.objectStore("blocks").getAllKeys();
          blocks.onsuccess = () => blocks.result.forEach(key => revoked.add(key));
          const store = tx.objectStore("sends"), all = store.getAll();
          all.onsuccess = () => sends.push(...survivingRows(store, all.result, validSendRow, row => row.updatedAt, this.now()));
        }
        const store = tx.objectStore("replies"), all = store.getAll();
        all.onsuccess = () => {
          for (const row of survivingRows(store, all.result, validReplyRow, row => row.persistedAt, this.now())) {
            if (row.revocationKey && revoked.has(row.revocationKey)) { store.delete(row.key); continue; }
            // Pre-upgrade rows may have a compound session key and a separate original session.
            replies.push(row.session ? { ...row, scope: { ...row.scope, session: row.session } } : row);
          }
        };
      }, database);
    }
    return { sends, replies };
  }
  async read(scope: DeliveryScope): Promise<{ sends: PendingSend[]; replies: StoredReply[]; receipts: JournalReceipt[] }> {
    if (!validScope(scope)) return { sends: [], replies: [], receipts: [] };
    const records = await this.records();
    const sends: PendingSend[] = [], receipts: JournalReceipt[] = [], replies: StoredReply[] = [];
    for (const row of records.sends) {
      if (scopeKey(row.scope) !== scopeKey(scope)) continue;
      this.observed.set(row.key, row.revision);
      if (row.receipt) receipts.push(row.receipt);
      else if (row.send) sends.push(validPendingSend(row.send)!);
    }
    sends.sort((a, b) => a.at - b.at);
    for (const row of records.replies) {
      if (scopeKey(row.scope) !== scopeKey(scope)) continue;
      const relation = classifyTurn(scope.project, row.scope.project ?? row.project);
      if (relation !== "unrelated") replies.push({ ...row, reply: normalizedReply(row.reply)!, unfiled: relation === "earlier" });
    }
    return { sends, replies, receipts };
  }
  async scopes(machine: StoredMachine): Promise<DeliveryScope[]> {
    if (deliveryScope(machine, "scope-check").accountState === "unsupported") return [];
    const scopes = new Map<string, DeliveryScope>();
    const { sends, replies } = await this.records();
    for (const row of [...sends, ...replies]) {
      const { project, ...scope } = row.scope;
      if (scope.hub === machine.id && scope.baseUrl === machine.baseUrl && scope.device === machine.deviceId) scopes.set(scopeKey(scope), scope);
    }
    return [...scopes.values()];
  }
  async reconcile(scope: DeliveryScope, before: PendingSend[], after: PendingSend[], fence: CredentialFence): Promise<"kept" | "too-long" | "blocked" | "not-saved"> {
    this.storageFailure = undefined;
    if (!validScope(scope)) return "not-saved";
    if (JSON.stringify(after).length > 64_000 || after.some((send) => !validPendingSend(send))) return "too-long";
    const prior = new Map(before.map((send) => [send.id, send]));
    const next = new Map(after.slice(-MAX_PENDING_SENDS).map((send) => [send.id, send]));
    const changes = [...new Set([...prior.keys(), ...next.keys()])].filter((id) => JSON.stringify(prior.get(id)) !== JSON.stringify(next.get(id)));
    const committedVersions = new Map<string, number>();
    const clearedClaims = new Set<string>();
    let rejected = false;
    try {
      await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) { rejected = true; return; }
          const store = tx.objectStore("sends");
          const all = store.getAll();
          all.onsuccess = () => {
            const records = new Map(survivingRows(store, all.result, validSendRow, row => row.updatedAt, this.now()).map(row => [row.key, row]));
            for (const id of changes) {
              const key = itemKey(scope, id);
              const row = records.get(key);
              if (row?.receipt || (row && !row.send)) continue;
              if (row && row.revision !== this.observed.get(key)) continue;
              if (!row && prior.has(id)) continue;
              if (!prior.has(id) && row) continue;
              const send = next.get(id);
              if (send && row?.owner && row.owner !== this.owner) continue;
              if (row?.send?.state === "held" && (send?.state === "sending" || send?.state === "unconfirmed")) continue;
              if (send?.state === "held" && row?.send?.state !== "held" && row !== undefined) continue;
              const revision = (row?.revision ?? 0) + 1;
              const updated = { key, scope, ...(send ? { send } : {}), revision, updatedAt: this.now(), ...(row?.flight ? { flight: row.flight, owner: row.owner, ...(row.claim ? { claim: row.claim } : {}) } : {}) } satisfies JournalSend;
              if (!send) clearedClaims.add(key);
              records.set(key, updated);
              store.put(updated);
              committedVersions.set(key, revision);
            }
            const rows = [...records.values()].sort((a, b) => b.updatedAt - a.updatedAt
              || Number(committedVersions.has(b.key)) - Number(committedVersions.has(a.key)));
            const scopes = new Set<string>();
            const counts = new Map<string, number>();
            const sizes = new Map<string, number>();
            for (const [index, row] of rows.entries()) {
              const identity = scopeKey(row.scope);
              if (row.send) scopes.add(identity);
              const count = (counts.get(identity) ?? 0) + (row.send ? 1 : 0);
              const chars = (sizes.get(identity) ?? 0) + (row.send ? JSON.stringify(row.send).length + 1 : 0);
              counts.set(identity, count); sizes.set(identity, chars);
              if (row.send && (scopes.size > 50 || count > MAX_PENDING_SENDS || chars > 64_000)) {
                store.put({ ...row, send: undefined, revision: row.revision + 1 });
                committedVersions.set(row.key, row.revision + 1);
              }
              if (index >= 2_000 || this.now() - row.updatedAt > 90 * 24 * 60 * 60 * 1_000) store.delete(row.key);
            }
          };
        };
      });
      for (const key of clearedClaims) this.wireClaims.delete(key);
      for (const [key, revision] of committedVersions) this.observed.set(key, revision);
      if (committedVersions.size) this.changed();
      return rejected ? "blocked" : "kept";
    } catch (error) {
      this.storageFailure = error instanceof DOMException ? error.name : error instanceof Error ? error.message : String(error);
      return "not-saved";
    }
  }
  private revoked(hub: string, fence: CredentialFence): Promise<boolean> {
    return this.transaction<boolean>(["blocks"], "readonly", (tx, done) => {
      const request = tx.objectStore("blocks").get(blockKey(hub, fence));
      request.onsuccess = () => done(Boolean(request.result));
    });
  }
  async readmit(scope: DeliveryScope, fence: CredentialFence): Promise<boolean> {
    if (!validScope(scope)) return false;
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return false;
    let cleared = false;
    try {
      // Finish any legacy purge before lifting the block.
      if (await this.revoked(scope.hub, fence)) await this.records();
      await Promise.all([DELIVERY_DB, REPLY_DB].map(database => this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const store = tx.objectStore("blocks"), key = blockKey(scope.hub, fence), get = store.get(key);
        get.onsuccess = () => { if (get.result) { store.delete(key); cleared = true; } };
      }, database)));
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
      await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) return;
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
      if (committed) this.wireClaims.delete(key);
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
      await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) return;
          const store = tx.objectStore("sends"), get = store.get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (row?.receipt) { result = "delivered"; return; }
            if (!row?.send || row.send.state === "held" || row.revision !== this.observed.get(key)) return;
            if (row.send.state === "sending" && row.send.sentAt !== undefined && this.now() < row.send.sentAt + RECEIPT_TIMEOUT_MS) return;
            if (row.send.target !== expected.target || row.send.text !== expected.text || row.send.replyTo !== expected.replyTo) return;
            const send = { ...row.send, state: "held" as const, at: this.now(), heldAt: this.now(), sentAt: undefined, error: undefined };
            revision = row.revision + 1;
            store.put({ key, scope, send, revision, updatedAt: this.now() } satisfies JournalSend);
            result = "kept";
          };
        };
      });
      if (revision !== undefined) { this.observed.set(key, revision); this.changed(); }
      return result;
    } catch { return "not-saved"; }
  }
  async importLegacy(scope: DeliveryScope, sends: PendingSend[], fence: CredentialFence): Promise<void> {
    if (!validScope(scope)) return;
    await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
      done(undefined);
      const store = tx.objectStore("sends");
      const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
      block.onsuccess = () => {
        if (block.result) return;
        const markerKey = JSON.stringify(["legacy-import", scopeKey(scope)]);
        const marker = tx.objectStore("blocks").get(markerKey);
        marker.onsuccess = () => {
        if (marker.result) return;
        for (const send of sends.slice(-MAX_PENDING_SENDS)) {
        if (!validPendingSend(send) || JSON.stringify(send).length > 64_000) continue;
        const key = itemKey(scope, send.id);
        const get = store.get(key);
        get.onsuccess = () => {
          if (get.result) return;
          store.put({ key, scope, send: { ...send, state: send.state === "sending" ? "unconfirmed" : send.state }, revision: 1, updatedAt: this.now() } satisfies JournalSend);
        };
        }
        tx.objectStore("blocks").put({ key: markerKey, credentialId: fence.credentialId } satisfies Block);
        };
      };
    });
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
    if (cancelled) { this.wireClaims.delete(key); this.changed(); }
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
      await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if ((block.result as Block | undefined)?.credentialId === fence.credentialId) return;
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
    this.observed.set(key, claimed.revision);
    const latest = await this.current(scope);
    if (!latest || !sameFence(latest, fence)) { this.changed(); return "stale"; }
    let sent: boolean | undefined;
    try {
      sent = await this.transaction<boolean | undefined>(["sends", "blocks"], "readonly", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if (block.result) return;
          const get = tx.objectStore("sends").get(key);
          get.onsuccess = () => {
            const row = validSendRow(get.result) ? get.result : undefined;
            if (!row?.send || row.receipt || row.owner !== this.owner || !row.flight || !sameFence(row.flight, fence)
              || row.claim !== claimed!.claim
              || row.send.target !== claimed!.send!.target || row.send.text !== claimed!.send!.text
              || row.send.replyTo !== claimed!.send!.replyTo) return;
            const attempts = this.wireClaims.get(key) ?? [];
            attempts.push(claimed!);
            this.wireClaims.set(key, attempts);
            let outcome: boolean | undefined;
            try { outcome = write(); } catch {  }
            if (outcome === false) {
              const index = attempts.indexOf(claimed!);
              if (index >= 0) attempts.splice(index, 1);
              if (!attempts.length) this.wireClaims.delete(key);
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
    const key = itemKey(scope, id), attempts = this.wireClaims.get(key);
    const claimed = attempts?.shift();
    if (!attempts?.length) this.wireClaims.delete(key);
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
      await this.transaction<void>(["sends", "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if (block.result) return;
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
    if (revision !== undefined) this.observed.set(key, revision);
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
          const key = JSON.stringify([scopeKey(write.scope), projectKey(write.scope.project), write.fence.credentialId, write.fence.generation]);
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
    if (await this.revoked(scope.hub, fence)) return saved;
    await this.transaction<void>(["replies", "blocks"], "readwrite", (tx, done) => {
      done(undefined);
      const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
      blocked.onsuccess = () => {
        if ((blocked.result as Block | undefined)?.credentialId === fence.credentialId) return;
        const store = tx.objectStore("replies");
        const all = store.getAll();
        all.onsuccess = () => {
          const rows = new Map<string, StoredReply>(all.result.map(row => [row.key, row]));
          const acknowledged = new Set<string>();
          writes.forEach(({ reply }, index) => {
            const key = replyKey(scope, reply.notification_id);
            const raw = rows.get(key);
            const existing = validReplyRow(raw) ? raw : undefined;
            if (raw !== undefined && !existing) return;
            if (existing && JSON.stringify(normalizedReply(existing.reply)) !== JSON.stringify(reply)) return;
            if (!existing || this.now() - existing.persistedAt > RETENTION_MS) {
              const row = { key, scope, reply, revocationKey: blockKey(scope.hub, fence), persistedAt: this.now() } satisfies StoredReply;
              store.put(row); rows.set(key, row);
            }
            acknowledged.add(key);
            saved[index] = true;
          });
          const survivors = survivingRows(store, [...rows.values()], validReplyRow, row => row.persistedAt, this.now())
            .sort((a, b) => Number(acknowledged.has(b.key)) - Number(acknowledged.has(a.key)) || b.persistedAt - a.persistedAt);
          for (const row of survivors.slice(REPLY_WRITE_BATCH)) store.delete(row.key);
        };
      };
    }, REPLY_DB);
    if (saved.some(Boolean)) this.changed();
    return saved;
  }
  async purge(hub: string, fence: CredentialFence): Promise<void> {
    for (const [key, attempts] of this.wireClaims) if (attempts[0]?.scope.hub === hub) this.wireClaims.delete(key);
    await Promise.all([DELIVERY_DB, REPLY_DB].map(database => {
      const stores = database === DELIVERY_DB ? ["sends", "replies"] : ["replies"];
      return this.transaction<void>([...stores, "blocks"], "readwrite", (tx, done) => {
        done(undefined);
        tx.objectStore("blocks").put({ key: blockKey(hub, fence), credentialId: fence.credentialId } satisfies Block);
        for (const name of stores) {
          const store = tx.objectStore(name);
          const all = store.getAll();
          all.onsuccess = () => {
            for (const row of all.result as (JournalSend | StoredReply)[]) if (!validScope(row.scope) || row.scope.hub === hub) {
              store.delete(row.key);
            }
          };
        }
      }, database);
    }));

    this.changed();
  }
}
