import { MAX_PENDING_SENDS, validPendingSend, type PendingSend } from "./conversation-store";
import { RECEIPT_TIMEOUT_MS, type ConversationHistory } from "./conversation-history";
import type { InboxEvent } from "./inbox/store";
import { projectInboxEvent, type InboxTurn } from "./inbox/projection";
import type { HubSession, MessageQueued, OperatorReply, StoredMachine } from "./types";

type Origin = { databaseId?: string; feedId?: string; accountId?: string };
export type DeliveryScope = Origin & { hub: string; baseUrl: string; device: string; session: string; accountState?: "unenrolled" | "enrolled" | "unsupported" };
export type CredentialFence = { credentialId: string; generation: number };
export const DELIVERY_DB = "cas-commander-delivery-v1";
const threadKey = (scope: DeliveryScope): string => JSON.stringify([scope.hub, scope.baseUrl, scope.device, scope.session, ...(scope.accountId ? [scope.accountId] : [])]);
export const scopeKey = (scope: DeliveryScope): string => scope.databaseId
  ? JSON.stringify([threadKey(scope), scope.databaseId]) : threadKey(scope);
export function deliveryScope(machine: StoredMachine, session: string, owner?: HubSession): DeliveryScope {
  const enrollment = machine.accountEnrollment;
  const enrolled = enrollment?.state === "enrolled" && [enrollment.account_id, enrollment.relay_device_id,
    enrollment.grant_generation, enrollment.feed_generation, enrollment.epoch, enrollment.verified_at]
    .every(field => typeof field === "string" && field.length > 0);
  const accountState = !enrollment || enrollment.state === "unenrolled" ? "unenrolled" : enrolled ? "enrolled" : "unsupported";
  return { hub: machine.id, baseUrl: machine.baseUrl, device: machine.deviceId, session, accountState,
    ...(enrolled ? { accountId: enrollment.account_id } : {}),
    ...(owner?.database_id ? { databaseId: owner.database_id, feedId: owner.operator_feed_id } : {}) };
}
export function credentialFence(machine: StoredMachine): CredentialFence {
  return { credentialId: machine.credentialId, generation: (machine as StoredMachine & { credentialGeneration?: number }).credentialGeneration ?? 0 };
}
export type JournalReceipt = MessageQueued & { sentAt: number };
export type JournalSend = { key: string; scope: DeliveryScope; send?: PendingSend; receipt?: JournalReceipt; revision: number; updatedAt: number; flight?: CredentialFence; owner?: string; claim?: string };
export type StoredReply = { inbox?: InboxEvent; key: string; scope: DeliveryScope; reply: OperatorReply; persistedAt: number };
type ReplyWrite = { at?: string; scope: DeliveryScope; reply: OperatorReply; fence: CredentialFence; done: (saved: boolean) => void };
type Block = { key: string; credentialId: string };
const itemKey = (scope: DeliveryScope, id: string | number) => JSON.stringify([scopeKey(scope), id]);
const blockKey = (hub: string, fence: CredentialFence) => JSON.stringify(["revoked", hub, fence.credentialId]);
const sameFence = (a: CredentialFence, b: CredentialFence) => a.credentialId === b.credentialId && a.generation === b.generation;

export const REPLY_WRITE_BATCH = 400;
const RETENTION_MS = 90 * 24 * 60 * 60 * 1_000;
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const finiteTime = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value >= 0;
const boundedText = (value: unknown, limit = 64_000): value is string => typeof value === "string" && value.length <= limit;
function validScope(value: unknown): value is DeliveryScope {
  return object(value) && ["hub", "baseUrl", "device", "session"].every(key => boundedText(value[key], 2_000) && Boolean(value[key]))
    && (value.databaseId === undefined || (boundedText(value.databaseId, 200) && !!value.databaseId))
    && (value.feedId === undefined || boundedText(value.feedId, 200))
    && (value.accountState === "enrolled" ? boundedText(value.accountId, 200) && !!value.accountId
      : !value.accountId && (value.accountState === undefined || value.accountState === "unenrolled"));
}
function validFence(value: unknown): value is CredentialFence {
  return object(value) && boundedText(value.credentialId, 2_000) && Boolean(value.credentialId)
    && Number.isSafeInteger(value.generation) && (value.generation as number) >= 0;
}
function recoverLegacySend(send: PendingSend): PendingSend {
  if (send.state === "sending") return { ...send, state: "unconfirmed" };
  return send.state === "held" ? { ...send, state: "error", error: "Destination unknown. Copy this message to send it again." } : send;
}
function validSendRow(value: unknown): value is JournalSend {
  if (!object(value) || !validScope(value.scope) || typeof value.key !== "string") return false;
  try {
    const id = JSON.parse(value.key)[1];
    if (typeof id !== "string" || itemKey(value.scope, id) !== value.key) return false;
  } catch { return false; }
  return Number.isSafeInteger(value.revision)
    && (value.revision as number) > 0 && finiteTime(value.updatedAt)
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
const turnKey = (hub: string, account: string, database: string, id: number) => JSON.stringify(["turn", hub, account, database, id]);
const replyKey = (scope: DeliveryScope, id: number) => scope.databaseId && scope.accountId
  ? turnKey(scope.hub, scope.accountId, scope.databaseId, id)
  : JSON.stringify(["turn", threadKey(scope), scope.databaseId, id]);
const bindingKey = (scope: DeliveryScope) => JSON.stringify(["binding", threadKey(scope)]);
const removalKey = (hub: string, databaseId: string) => JSON.stringify(["removed-through", hub, databaseId]);
type Binding = { key: string; scope: DeliveryScope };
type HistoryTransaction = {
  store: IDBObjectStore;
  rows: Map<string, StoredReply>;
  feed: Map<string, InboxEvent>;
  bindings: Map<string, Binding>;
  blocked: Set<string>;
  removed: Map<string, number>;
  retired: Map<string, number>;
  sends: JournalSend[];
};
function validReplyRow(value: unknown): value is StoredReply {
  return object(value) && validScope(value.scope) && finiteTime(value.persistedAt)
    && Boolean(normalizedReply(value.reply)) && (value.key === itemKey(value.scope, (value.reply as OperatorReply).notification_id)
      || value.key === replyKey(value.scope, (value.reply as OperatorReply).notification_id));
}
// A legacy Remove can leave no numbered history at all. Compare the
// original creation time, never the time the browser received a replay.
function removedTurn(retired: Map<string, number>, removed: Map<string, number>, hub: string,
  database: string | undefined, id: number, at?: string): boolean {
  if (database && id <= (removed.get(removalKey(hub, database)) ?? 0)) return true;
  const cutoff = retired.get(hub);
  return cutoff !== undefined && at !== undefined && !(Date.parse(at) > cutoff);
}

// An enrolled reply has one body. Its feed route carries the transport
// receipt, and the local row supplies the body when both inputs arrived.
function routeOnly(event: InboxEvent): InboxEvent {
  const plain = event.plaintext as { snapshot: Record<string, unknown> };
  return { ...event, plaintext: { ...plain, snapshot: { ...plain.snapshot, prompt: undefined } } };
}
function withBody(event: InboxEvent, reply: OperatorReply): InboxEvent {
  const plain = event.plaintext as { snapshot: Record<string, unknown> };
  return { ...event, plaintext: { ...plain, snapshot: { ...plain.snapshot, prompt: JSON.stringify({ schema_version: 2, ...reply }) } } };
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
    if (this.channel) this.channel.onmessage = ({ data }) => {
      if (typeof data?.removed === "string") this.onRemoved?.(data.removed);
      this.onChange?.();
    };
  }
  close(): void { this.channel?.close(); this.wireClaims.clear(); }
  enrollmentChanged(): void { this.changed(); this.onChange?.(); }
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
        for (const name of ["sends", "replies", "blocks"]) request.result.createObjectStore(name, { keyPath: "key" });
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
  // v1 opens an explicit database version and must still be able to Remove.
  // It prunes *every* row in replies and sends but only addresses individual
  // revocation keys in blocks. Keep versioned history beside those fences so
  // importing, checking removal and writing a turn share one strict commit.
  onRemoved?: (hub: string) => void;
  inboxBeforePurge?: (hub: string) => Promise<InboxTurn[]>;
  afterPurge?: () => void;
  onPurge?: (hub: string) => Promise<void>;
  // After re-pairing the hub sends the old history again. Only the
  // originating SQLite database owns these notification numbers.
  private readonly retired = new Map<string, number>();
  private readonly removed = new Map<string, number>();
  wasRemoved(hub: string, databaseId: string | undefined, id: number, at?: string): boolean {
    return removedTurn(this.retired, this.removed, hub, databaseId, id, at);
  }
  // Commit the body under the same removal fence as device replies.
  // The legacy feed store receives only the cursor and transport receipts.
  async commitEvents(events: InboxEvent[]): Promise<InboxEvent[]> {
    return this.history(({ store, rows, feed, retired, removed }, done) => {
      const receipts: InboxEvent[] = [];
      for (const event of events) {
        if (event.scope !== "session" || event.verification !== "verified") { receipts.push(event); continue; }
        const turn = projectInboxEvent(event);
        const part = object(event.plaintext) && event.plaintext.type === "cas.operator.part" ? event.plaintext : undefined;
        const database = turn?.databaseId ?? (typeof part?.database_id === "string" ? part.database_id : undefined);
        const id = turn && turn.kind !== "command" ? turn.notificationId : Number(part?.prompt_id);
        const at = turn?.at ?? (typeof part?.created_at === "string" ? part.created_at : undefined);
        if (retired.has(event.hubId) && (!at || removedTurn(retired, removed, event.hubId, database, id, at))) continue;
        const key = turn && turn.kind !== "command" && database
          ? turnKey(event.hubId, event.accountId, database, id) : JSON.stringify(["feed", event.accountId, event.eventId]);
        const local = rows.get(key);
        if (!feed.has(key)) {
          const inbox = local ? routeOnly(event) : event;
          store.put({ ...local, key, inbox });
          feed.set(key, inbox);
        }
        receipts.push({ ...event, plaintext: null });
      }
      done(receipts);
    });
  }
  async retainedEvents(events: InboxEvent[]): Promise<InboxEvent[]> {
    return this.history(({ feed, rows, retired, removed }, done) => {
      const saved = new Map<string, InboxEvent>();
      for (const [key, event] of feed) {
        const reply = rows.get(key)?.reply;
        saved.set(event.eventId, reply ? withBody(event, reply) : event);
      }
      const result: InboxEvent[] = [];
      for (const receipt of events) {
        if (receipt.scope !== "session" || receipt.verification !== "verified") { result.push(receipt); continue; }
        const stored = saved.get(receipt.eventId);
        if (stored && stored.accountId === receipt.accountId && stored.hubId === receipt.hubId && stored.feedGeneration === receipt.feedGeneration) {
          result.push(stored);
        } else if (receipt.plaintext) {
          const turn = projectInboxEvent(receipt);
          if (!retired.has(receipt.hubId) || (turn && !removedTurn(retired, removed, receipt.hubId, turn.databaseId,
            turn.kind === "command" ? NaN : turn.notificationId, turn.at))) result.push(receipt);
        }
      }
      done(result);
    });
  }
  async forgetAccount(account: string): Promise<void> {
    await this.history<void>(({ store, feed, rows }, done) => {
      for (const [key, event] of feed) {
        if (event.accountId !== account) continue;
        const row = rows.get(key);
        if (row) store.put({ ...row, inbox: undefined });
        else store.delete(key);
      }
      done(undefined);
    });
  }
  private async history<T>(run: (state: HistoryTransaction, done: (value: T) => void) => void, remove?: Block, enrollment?: DeliveryScope): Promise<T> {
    const retired = new Map<string, number>();
    const migrated = new Map<string, JournalSend>();
    const pending = new Map<string, string>();
    const removed = new Map<string, number>();
    const remember = (store: IDBObjectStore, hub: string, databaseId: string, id: number) => {
      const key = removalKey(hub, databaseId);
      if (id <= (removed.get(key) ?? 0)) return;
      removed.set(key, id);
      store.put({ key, through: id });
    };
    const result = await this.transaction<T>(["sends", "replies", "blocks"], "readwrite", (tx, done) => {
      const store = tx.objectStore("blocks"), legacy = tx.objectStore("replies");
      if (remove) store.put(remove);
      const oldSends = tx.objectStore("sends");
      const all = store.getAll(), old = legacy.getAll(), outgoing = oldSends.getAll();
      outgoing.onsuccess = () => {
        const blocked = new Set<string>(), purged = new Set<string>();
        const rows = new Map<string, StoredReply>(), bindings = new Map<string, Binding>();
        for (const entry of all.result) {
          if (entry.retiredAt !== undefined) retired.set(entry.hub, entry.retiredAt);
          if (entry.through) removed.set(entry.key, entry.through);
          if (entry.cleanup) pending.set(entry.hub, entry.cleanup);
          if (!entry.credentialId) continue;
          blocked.add(entry.key);
          if (entry.applied) continue;
          const [type, hub, id] = JSON.parse(entry.key);
          if (type !== "revoked" || id !== entry.credentialId) continue;
          // The legacy purge is hub-wide even if it used a rotated credential.
          purged.add(hub);
          store.put({ ...entry, applied: true });
          const cleanup = crypto.randomUUID();
          pending.set(hub, cleanup);
          store.put({ key: JSON.stringify(["cleanup", hub]), hub, cleanup });
        }
        for (const hub of purged) {
          retired.set(hub, this.now());
          store.put({ key: JSON.stringify(["retired", hub]), hub, retiredAt: retired.get(hub) });
        }
        const records = new Map(all.result.map(entry => [entry.key, entry]));
        // Consume v1 rows once. Removal permanently retires this machine's
        // unqualified writer, even if a tab later replays its old snapshot.
        for (const entry of outgoing.result) {
          if (!validSendRow(entry)) continue;
          const { scope } = entry;
          if (retired.has(scope.hub)) { oldSends.delete(entry.key); continue; }
          if (!enrollment || scope.hub !== enrollment.hub || scope.device !== enrollment.device
            || scope.baseUrl !== enrollment.baseUrl || (scope.accountId && scope.accountId !== enrollment.accountId)) continue;
          oldSends.delete(entry.key);
          if (records.has(entry.key)) continue;
          const row = { ...entry, send: entry.send && recoverLegacySend(entry.send) };
          store.put(row);
          records.set(entry.key, row);
        }
        for (const entry of old.result) {
          if (!validReplyRow(entry) || retired.has(entry.scope.hub)) continue;
          const key = replyKey(entry.scope, entry.reply.notification_id);
          if (records.has(key)) continue;
          const row = { ...entry, key };
          store.put(row);
          records.set(key, row);
        }
        if (old.result.length) legacy.clear();
        const feed = new Map<string, InboxEvent>();
        const sends: JournalSend[] = [];
        for (let entry of records.values()) {
          if (entry.inbox) {
            const event: InboxEvent = entry.inbox;
            if (purged.has(event.hubId)) {
              const turn = projectInboxEvent(event);
              if (turn && turn.kind !== "command" && turn.databaseId) remember(store, event.hubId, turn.databaseId, turn.notificationId);
              store.delete(entry.key);
              continue;
            }
            feed.set(entry.key, event);
          }
          if (!validScope(entry.scope)) continue;
          const prior: DeliveryScope = entry.scope;
          if (purged.has(prior.hub)) {
            if (prior.databaseId && validReplyRow(entry)) remember(store, prior.hub, prior.databaseId, entry.reply.notification_id);
            store.delete(entry.key);
            continue;
          }
          // Adopt this installation's pre-enrollment rows in the same
          // transaction as the first enrolled read. Never transfer accounts.
          if (enrollment?.accountId && !prior.accountId && prior.hub === enrollment.hub
            && prior.device === enrollment.device && prior.baseUrl === enrollment.baseUrl) {
            const scope = { ...prior, accountState: "enrolled" as const, accountId: enrollment.accountId };
            const key = entry.key === bindingKey(prior) ? bindingKey(scope) : validReplyRow(entry)
              ? replyKey(scope, entry.reply.notification_id) : validSendRow(entry)
              ? itemKey(scope, JSON.parse(entry.key)[1]) : undefined;
            store.delete(entry.key);
            if (!key) continue;
            const existing = records.get(key);
            if (existing && (!existing.inbox || existing.reply)) continue;
            const updated = { ...entry, scope, key, ...(existing ? { inbox: routeOnly(existing.inbox) } : {}) };
            if (updated.inbox) feed.set(key, updated.inbox);
            if (validSendRow(updated)) migrated.set(entry.key, updated);
            store.put(updated);
            entry = updated;
          }
          if (entry.key === bindingKey(entry.scope)) bindings.set(entry.key, entry);
          else if (validReplyRow(entry) && this.now() - entry.persistedAt <= RETENTION_MS) rows.set(entry.key, entry);
          else if (validSendRow(entry) && this.now() - entry.updatedAt <= RETENTION_MS) sends.push(entry);
          else store.delete(entry.key);
        }
        run({ store, rows, feed, bindings, blocked, removed, retired, sends }, done);
      };
    });
    for (const [old, row] of migrated) {
      const attempts = this.wireClaims.get(old);
      if (attempts) {
        this.wireClaims.delete(old);
        this.wireClaims.set(row.key, attempts.map(claim => ({ ...claim, key: row.key, scope: row.scope })));
      }
      if (this.observed.get(old) === row.revision) this.observed.set(row.key, row.revision);
    }
    for (const [hub, cutoff] of retired) this.retired.set(hub, cutoff);
    // The account feed is a separate input database. Resume interrupted
    // cleanup before returning a snapshot or allowing readmission.
    for (const [hub, token] of pending) {
      this.onRemoved?.(hub);
      this.channel?.postMessage({ removed: hub });
      const turns = await this.inboxBeforePurge?.(hub);
      if (turns?.length) await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        const store = tx.objectStore("blocks");
        const all = store.getAll();
        all.onsuccess = () => {
          for (const row of all.result) if (row.through) removed.set(row.key, row.through);
          for (const turn of turns) if (turn.kind !== "command" && turn.databaseId && turn.hubId === hub)
            remember(store, hub, turn.databaseId, turn.notificationId);
          done(undefined);
        };
      });
      await this.onPurge?.(hub);
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        const store = tx.objectStore("blocks"), key = JSON.stringify(["cleanup", hub]), check = store.get(key);
        check.onsuccess = () => { if (check.result?.cleanup === token) store.delete(key); done(undefined); };
      });
    }
    for (const [key, id] of removed) this.removed.set(key, Math.max(id, this.removed.get(key) ?? 0));
    if (pending.size) this.afterPurge?.();
    return result;
  }
  async recover(): Promise<void> {
    await this.history<void>((_, done) => done(undefined));
  }
  async catalog(machine: StoredMachine, sessions: HubSession[], live: boolean): Promise<HubSession[]> {
    const fence = credentialFence(machine);
    return this.history<HubSession[]>(({ store, bindings, blocked }, done) => {
      done(sessions.map(session => {
        const scope = deliveryScope(machine, session.name, session);
        const key = bindingKey(scope);
        const saved = bindings.get(key)?.scope;
        if (!live && saved && !scope.databaseId) return { ...session, earlierDatabaseId: saved.databaseId };
        if (live && scope.databaseId && validScope(scope) && !blocked.has(blockKey(machine.id, fence))
          && (scope.databaseId !== saved?.databaseId || scope.feedId !== saved?.feedId)) store.put({ key, scope });
        return session;
      }));
    }, undefined, deliveryScope(machine, "catalog"));
  }
  // Only an exact database can own local numbers. Feed membership is a
  // routing constraint, never proof of origin. Earlier turns cannot answer
  // current asks, consume their IDs or mutate delivery state.
  restore(history: ConversationHistory, session: HubSession, replies: StoredReply[], inbox: InboxTurn[]): void {
    const owner = session.database_id;
    const visible = owner ?? session.earlierDatabaseId;
    const turns = new Map<string, InboxTurn | StoredReply>();
    for (const turn of inbox) {
      if (turn.kind === "command" || turn.session !== session.name) continue;
      if (this.wasRemoved(turn.hubId, turn.databaseId, turn.notificationId, turn.at)) continue;
      if (turn.databaseId && turn.databaseId !== visible) continue;
      if (!turn.databaseId && session.operator_feed_id && session.operator_feed_id !== turn.projectId) continue;
      turns.set(turn.databaseId ? JSON.stringify([turn.databaseId, turn.notificationId]) : turn.eventId, turn);
    }
    for (const row of replies) {
      if (row.scope.session !== session.name || (row.scope.databaseId && row.scope.databaseId !== visible)) continue;
      if (this.wasRemoved(row.scope.hub, row.scope.databaseId, row.reply.notification_id)) continue;
      turns.set(JSON.stringify([row.scope.databaseId, row.reply.notification_id]), row);
    }
    for (const [key, turn] of turns) {
      const local = "reply" in turn;
      const database = local ? turn.scope.databaseId : turn.databaseId;
      const feed = local ? turn.scope.feedId : turn.projectId;
      const current = !!owner && owner === database && (!feed || session.operator_feed_id === feed);
      const at = local ? turn.persistedAt : Date.parse(turn.at);
      const stamp = new Date(Number.isFinite(at) ? at : 0).toISOString();
      if (!local && turn.kind === "message") {
        if (current) history.hydrateSend({ notification_id: turn.notificationId, target: "supervisor", text: turn.text,
          state: "acknowledged", stamped: true, device_id: turn.deviceId, operator_label: turn.operatorLabel, session: session.name, at: stamp });
        else history.retainEarlier(key, { kind: "send", at, value: { id: key, notificationId: turn.notificationId, target: "supervisor", text: turn.text, state: "acknowledged" } }, database);
      } else if (local || turn.kind === "reply") {
        const reply: OperatorReply = local ? turn.reply : {
          notification_id: turn.notificationId, reply_to: turn.replyTo, answered_ids: turn.answeredIds,
          message: turn.message, summary: turn.summary, device_id: turn.deviceId,
          kind: turn.turnKind as OperatorReply["kind"], attachments: turn.attachments as OperatorReply["attachments"],
        };
        if (current) history.hydrateKeptReply({ ...reply, device_persisted: true, at: stamp, session: session.name });
        else history.retainEarlier(key, { kind: "reply", at, value: reply }, database);
      }
    }
  }
  async read(scope: DeliveryScope, stopped = false): Promise<{ recoverable?: PendingSend[]; sends: PendingSend[]; replies: StoredReply[]; receipts: JournalReceipt[] }> {
    if (!validScope(scope)) return { sends: [], replies: [], receipts: [] };
    return this.history(({ rows, sends }, done) => {
      const pending: PendingSend[] = [], recoverable: PendingSend[] = [], receipts: JournalReceipt[] = [];
      for (const row of sends) {
        if (scopeKey(row.scope) !== scopeKey(scope)) {
          if (row.send && !row.receipt && threadKey(row.scope) === threadKey(scope)
            && (!row.scope.databaseId || stopped)) recoverable.push(row.send);
          continue;
        }
        this.observed.set(row.key, row.revision);
        if (row.receipt) receipts.push(row.receipt);
        else if (row.send) pending.push(validPendingSend(row.send)!);
      }
      pending.sort((a, b) => a.at - b.at);
      const replies = [...rows.values()].filter(row => threadKey(row.scope) === threadKey(scope));
      done({ sends: pending, replies, receipts, ...(recoverable.length ? { recoverable } : {}) });
    }, undefined, scope);
  }
  async scopes(machine: StoredMachine): Promise<DeliveryScope[]> {
    const enrollment = deliveryScope(machine, "scope-check");
    if (enrollment.accountState === "unsupported") return [];
    return this.history<DeliveryScope[]>(({ rows, sends }, done) => {
      const scopes = new Map<string, DeliveryScope>();
      for (const { scope } of [...sends, ...rows.values()]) {
        if (threadKey(scope) === threadKey(deliveryScope(machine, scope.session))) scopes.set(scope.session, scope);
      }
      done([...scopes.values()]);
    }, undefined, enrollment);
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
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) { rejected = true; return; }
          const store = tx.objectStore("blocks");
          const all = store.getAll();
          all.onsuccess = () => {
            const records = new Map(all.result.filter(validSendRow).map(row => [row.key, row]));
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
  async readmit(scope: DeliveryScope, fence: CredentialFence): Promise<boolean> {
    if (!validScope(scope)) return false;
    const accepted = await this.current(scope);
    if (!accepted || !sameFence(accepted, fence)) return false;
    let cleared = false;
    try {
      await this.recover();
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const store = tx.objectStore("blocks"), key = blockKey(scope.hub, fence), get = store.get(key);
        get.onsuccess = () => { if (get.result?.applied) { store.delete(key); cleared = true; } };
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
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) return;
          const store = tx.objectStore("blocks"), get = store.get(key);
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
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const blocked = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        blocked.onsuccess = () => {
          if (blocked.result) return;
          const store = tx.objectStore("blocks"), get = store.get(key);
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
    await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
      done(undefined);
      const store = tx.objectStore("blocks");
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
          store.put({ key, scope, send: recoverLegacySend(send), revision: 1, updatedAt: this.now() } satisfies JournalSend);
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
    await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
      done(undefined);
      const store = tx.objectStore("blocks");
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
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const binding = tx.objectStore("blocks").get(bindingKey(scope));
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if (block.result || (binding.result && binding.result.scope.databaseId !== scope.databaseId)) return;
          const store = tx.objectStore("blocks");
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
      sent = await this.transaction<boolean | undefined>(["blocks"], "readonly", (tx, done) => {
        done(undefined);
        const binding = tx.objectStore("blocks").get(bindingKey(scope));
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if (block.result || (binding.result && binding.result.scope.databaseId !== scope.databaseId)) return;
          const get = tx.objectStore("blocks").get(key);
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
      await this.transaction<void>(["blocks"], "readwrite", (tx, done) => {
        done(undefined);
        const block = tx.objectStore("blocks").get(blockKey(scope.hub, fence));
        block.onsuccess = () => {
          if (block.result) return;
          const store = tx.objectStore("blocks"), get = store.get(key);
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
      this.replyWrites.push({ scope, at: reply.at, reply: normalized, fence, done: resolve });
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
    await this.history<void>(({ store, rows, feed, bindings, blocked, removed, retired }, done) => {
      done(undefined);
      if (blocked.has(blockKey(scope.hub, fence))) return;
      const written = new Set<string>();
      writes.forEach(({ scope, reply, at }, index) => {
        if (removedTurn(retired, removed, scope.hub, scope.databaseId, reply.notification_id, at)) return;
        const owner = bindings.get(bindingKey(scope))?.scope;
        if (owner && (owner.databaseId !== scope.databaseId || owner.feedId !== scope.feedId)) return;
        if (!owner && scope.databaseId) store.put({ key: bindingKey(scope), scope });
        const key = replyKey(scope, reply.notification_id);
        const existing = rows.get(key);
        if (existing && JSON.stringify(normalizedReply(existing.reply)) !== JSON.stringify(reply)) return;
        if (!existing) {
          const event = feed.get(key);
          const row = { key, scope, reply, persistedAt: this.now(), ...(event ? { inbox: routeOnly(event) } : {}) };
          store.put(row);
          rows.set(key, row);
        }
        written.add(key);
        saved[index] = true;
      });
      const retained = [...rows.values()].filter(row => row.scope.hub === scope.hub)
        .sort((a, b) => Number(written.has(b.key)) - Number(written.has(a.key)) || b.persistedAt - a.persistedAt);
      for (const row of retained.slice(REPLY_WRITE_BATCH)) {
        if (row.inbox) store.put({ key: row.key, inbox: withBody(row.inbox, row.reply) });
        else store.delete(row.key);
      }
    });
    if (saved.some(Boolean)) this.changed();
    return saved;
  }
  async purge(hub: string, fence: CredentialFence): Promise<void> {
    for (const [key, attempts] of this.wireClaims) if (attempts[0]?.scope.hub === hub) this.wireClaims.delete(key);
    await this.history<void>((_, done) => done(undefined),
      { key: blockKey(hub, fence), credentialId: fence.credentialId });
    this.changed();
  }
}
