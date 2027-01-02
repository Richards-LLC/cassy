import { IDBFactory, IDBDatabase, IDBObjectStore } from "fake-indexeddb";
import { describe, expect, it, vi } from "vitest";
import { CommanderJournal, deliveryScope, DELIVERY_DB, type CredentialFence, type DeliveryScope, type StoredReply } from "./commander-journal";
import type { PendingSend } from "./conversation-store";
import { ConversationHistory, RECEIPT_TIMEOUT_MS } from "./conversation-history";

const scope: DeliveryScope = { hub: "hub-a", database_id: "db-a", baseUrl: "https://hub.example", device: "phone", session: "session-a" };
const fence: CredentialFence = { credentialId: "credential-a", generation: 1 };
const send = (id: string): PendingSend => ({ id, target: "supervisor", text: `message ${id}`, state: "held", at: 1_000, heldAt: 1_000 });
const reply = { notification_id: 42, reply_to: null, message: "Reply", summary: "", device_id: "phone" };
function journals(now = () => 1_000) {
  const db = new IDBFactory();
  let elapsed = 0;
  const make = () => new CommanderJournal(db, async () => fence, () => now() + elapsed, false);
  return { a: make(), b: make(), make, db, timeout: () => { elapsed += RECEIPT_TIMEOUT_MS; } };
}

describe("atomic Commander journal", () => {
  it("drops the v1 cache and fences replay by machine notification ID across re-pairing", async () => {
    const { db, a, b } = journals();
    await new Promise<void>((resolve, reject) => {
      const open = db.open("cas-commander-delivery-v1");
      open.onsuccess = () => { open.result.close(); resolve(); };
      open.onerror = () => reject(open.error);
    });
    const other = { ...scope, database_id: "db-b" };
    expect(await a.persistReply(scope, reply, fence)).toBe(true);
    expect(await a.persistReply(other, reply, fence)).toBe(true);
    expect((await db.databases()).map(db => db.name)).toEqual([DELIVERY_DB]);
    expect((await a.read(scope)).replies[0].key).toEqual(["hub-a", "db-a", 42]);
    await a.purge(scope.hub, fence, { "db-a": 51 });
    expect(await b.readmit(scope, fence)).toBe(true);
    expect(await b.removedThrough(scope.hub)).toEqual({ "db-a": 51, "db-b": 42 });
    expect(await b.persistReply(scope, { ...reply, notification_id: 51 }, fence)).toBe(false);
    expect(await b.persistReply(other, { ...reply, notification_id: 43 }, fence)).toBe(true);
    expect((await a.read(scope)).replies).toEqual([]);
  });

  it.each(["existing", "restored"])("does not offer Retry in a %s peer history while a real journal claim is in flight (cas-fb48)", async (mode) => {
    const db = new IDBFactory(), history = new ConversationHistory();
    let now = 1_000, checks = 0;
    let release!: () => void, entered!: () => void;
    const barrier = new Promise<void>(resolve => { release = resolve; });
    const claimed = new Promise<void>(resolve => { entered = resolve; });
    const peer = new CommanderJournal(db, async () => fence, () => now, false);
    const writer = new CommanderJournal(db, async () => {
      if (++checks === 2) { entered(); await barrier; }
      return fence;
    }, () => now, false);
    const item = send("peer-flight");
    await writer.reconcile(scope, [], [item], fence);
    if (mode === "existing") history.restorePending((await peer.read(scope)).sends, now);
    let writes = 0;
    const dispatch = writer.dispatch(scope, item.id, fence, () => { writes++; return true; });
    await claimed;
    now += 200;
    const snapshot = await peer.read(scope);
    expect(snapshot.sends[0].state).toBe("sending");
    history.synchronizePending(snapshot.sends, now, snapshot.receipts);
    const event = history.events[0];
    try {
      expect(event.kind === "send" && history.canRetrySend(event.value), "Retry must wait for the peer's receipt deadline").toBe(false);
      expect(history.nextReceiptCheck(now)).toBe(RECEIPT_TIMEOUT_MS - 200);
      expect(history.unconfirmSilent(1_000 + RECEIPT_TIMEOUT_MS - 1)).toEqual([]);
      expect(history.unconfirmSilent(1_000 + RECEIPT_TIMEOUT_MS)).toEqual([item.id]);
      expect(event.kind === "send" && history.canRetrySend(event.value)).toBe(true);
    } finally { release(); await dispatch; writer.close(); peer.close(); }
    expect(writes).toBe(1);
  });
  it("rejects an explicit peer Retry until the journal claim times out (cas-fb48)", async () => {
    const { a, b, timeout } = journals();
    const item = send("premature-retry");
    await a.reconcile(scope, [], [item], fence);
    let writes = 0;
    await a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    await b.read(scope);
    expect(await b.retry(scope, item.id, fence, item)).toBe("not-saved");
    expect(await b.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("unconfirmed");
    expect(writes).toBe(1);
    timeout();
    expect(await b.retry(scope, item.id, fence, item)).toBe("kept");
  });
  it("durable history settles a fresh restored peer claim without a second bubble (cas-fb48)", async () => {
    const { a, b } = journals(), history = new ConversationHistory();
    const item = send("peer-history");
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    history.restorePending((await b.read(scope)).sends, 1_200);
    history.hydrateSend({ notification_id: 99, target: item.target, text: item.text, state: "acknowledged", stamped: true, device_id: scope.device, at: new Date(1_200).toISOString() }, 1_200);
    expect(history.events).toHaveLength(1);
    expect(history.events[0]).toMatchObject({ value: { id: item.id, notificationId: 99, state: "acknowledged" } });
    expect(history.pendingSends()).toEqual([]);
  });
  it("a reply in a peer tab cannot shorten the writer's receipt clock (cas-fb48; cas-1185)", async () => {
    const { a, b } = journals(), history = new ConversationHistory();
    const item = send("peer-reply");
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    history.restorePending((await b.read(scope)).sends, 1_200);
    history.receive({ notification_id: 20, reply_to: null, message: "A reply on this tab", summary: "", device_id: scope.device }, 1_300);
    expect(history.unconfirmSilent(6_300)).toEqual([]);
    expect(history.nextReceiptCheck(6_300)).toBe(1_000 + RECEIPT_TIMEOUT_MS - 6_300);
    expect(history.unconfirmSilent(1_000 + RECEIPT_TIMEOUT_MS)).toEqual([item.id]);
  });
  it("requeues an existing history row after a claim makes no socket write (cas-9dc6)", async () => {
    const db = new IDBFactory(), history = new ConversationHistory();
    const peer = new CommanderJournal(db, async () => fence, () => 1_000, false);
    let inspectClaim = false, observedClaim = false;
    const writer = new CommanderJournal(db, async () => {
      if (inspectClaim) {
        const snapshot = await peer.read(scope);
        if (snapshot.sends[0]?.state === "sending") {
          observedClaim = true;
          expect(history.synchronizePending(snapshot.sends, 1_010)).toEqual([]);
          expect(history.pendingSends()[0].state).toBe("sending");
        }
      }
      return fence;
    }, () => 1_000, false);
    const item = send("readiness-gap");
    await writer.reconcile(scope, [], [item], fence);
    history.restorePending((await peer.read(scope)).sends, 1_000);
    inspectClaim = true;
    expect(await writer.dispatch(scope, item.id, fence, () => false)).toBe("waiting");
    inspectClaim = false;
    expect(observedClaim).toBe(true);
    const reset = await peer.read(scope);
    expect(history.synchronizePending(reset.sends, 1_020)).toEqual([item]);
    expect(history.events).toHaveLength(1);
    expect(history.pendingSends()[0]).toMatchObject({ id: item.id, state: "held" });
    expect(history.pendingSends()[0].sentAt).toBeUndefined();
    expect(history.synchronizePending(reset.sends, 1_030), "already queued rows are not queued twice").toEqual([]);
    let writes = 0;
    expect(await peer.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("written");
    await peer.acknowledge(scope, { client_ref: item.id, notification_id: 99, target: item.target, stamped: true }, fence);
    const confirmed = await writer.read(scope);
    expect(history.synchronizePending(confirmed.sends, 1_040, confirmed.receipts)).toEqual([]);
    expect(history.synchronizePending(reset.sends, 1_050), "a stale held snapshot cannot requeue a delivered row").toEqual([]);
    expect(history.events).toHaveLength(1);
    expect(writes).toBe(1);
    const event = history.events[0];
    expect(event.kind === "send" && history.showsDeliveryStatus(event.value)).toBe(true);
  });
  it("an authoritative no-delivery refusal makes Cancel durable and strips the private payload", async () => {
    const { a, b, make, db } = journals();
    const item = send("refused");
    await a.reconcile(scope, [], [item], fence);
    expect(await a.dispatch(scope, item.id, fence, () => true)).toBe("written");
    expect(await b.refuse(scope, item.id, fence, "upstream unavailable", true)).toBe("stale");
    expect(await a.refuse(scope, item.id, fence, "upstream unavailable", true)).toBe("held");
    expect((await b.read(scope)).sends[0].state).toBe("held");
    expect(await b.cancel(scope, item.id)).toBe(true);
    const request = db.open(DELIVERY_DB, 1);
    const records = await new Promise<unknown[]>(resolve => { request.onsuccess = () => {
      const database = request.result, tx = database.transaction("sends", "readonly"), read = tx.objectStore("sends").getAll();
      tx.oncomplete = () => { database.close(); resolve(read.result); };
    }; });
    expect(JSON.stringify(records)).not.toContain(item.text);
    expect(records).toHaveLength(1);
    let writes = 0;
    expect(await make().dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("unconfirmed");
    expect(writes).toBe(0);
  });
  it("an old refusal cannot re-hold a newer same-tab Retry; the newer attempt can still be refused", async () => {
    const { a, b, timeout } = journals();
    const item = send("retried");
    await a.reconcile(scope, [], [item], fence);
    let writes = 0;
    await a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    timeout();
    expect(await a.retry(scope, item.id, fence, item)).toBe("kept");
    await a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    expect(await a.refuse(scope, item.id, fence, "late old refusal", true)).toBe("stale");
    expect(await b.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("unconfirmed");
    expect(writes).toBe(2);
    expect(await a.refuse(scope, item.id, fence, "new refusal", true)).toBe("held");
    expect(await b.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("written");
    expect(writes).toBe(3);
  });
  it("receipts and cancellation beat late refusals and freshly observed stale private captions", async () => {
    const { a, b } = journals();
    const confirmed = send("confirmed"), cancelled = send("cancelled");
    await a.reconcile(scope, [], [confirmed, cancelled], fence);
    await a.dispatch(scope, confirmed.id, fence, () => true);
    await a.acknowledge(scope, { client_ref: confirmed.id, notification_id: 99, target: confirmed.target, stamped: true }, fence);
    expect(await a.refuse(scope, confirmed.id, fence, "late", true)).toBe("stale");
    await a.dispatch(scope, cancelled.id, fence, () => true);
    expect(await a.refuse(scope, cancelled.id, fence, "unavailable", true)).toBe("held");
    expect(await a.cancel(scope, cancelled.id)).toBe(true);
    await b.read(scope);
    await b.reconcile(scope, [cancelled], [{ ...cancelled, state: "unconfirmed" }], fence);
    expect((await b.read(scope)).sends).toEqual([]);
    expect((await b.read(scope)).receipts[0].notification_id).toBe(99);
  });
  it("a nonretryable refusal stays Not sent, and consumes its attempt before a later Retry", async () => {
    const { a } = journals();
    const item = send("refused");
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    expect(await a.refuse(scope, item.id, fence, "control required", false)).toBe("refused");
    expect((await a.read(scope)).sends[0]).toMatchObject({ state: "error", error: "control required" });
    expect(await a.retry(scope, item.id, fence, item)).toBe("kept");
    await a.dispatch(scope, item.id, fence, () => true);
    expect(await a.refuse(scope, item.id, fence, "unavailable", true)).toBe("held");
  });

  it("one confirmed ref settles both tab histories without retaining a private send payload (cas-9dc6)", async () => {
    const { a, b, db } = journals();
    const first = new ConversationHistory(), second = new ConversationHistory();
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    first.restorePending((await a.read(scope)).sends, 1_000);
    second.restorePending((await b.read(scope)).sends, 1_000);
    await a.dispatch(scope, item.id, fence, () => true);
    const receipt = { client_ref: item.id, notification_id: 99, target: item.target, stamped: true, operator_label: "Ben", device_label: "Phone" };
    expect(await a.acknowledge(scope, receipt, fence)).toBe(true);
    for (const [journal, history] of [[a, first], [b, second]] as const) {
      const snapshot = await journal.read(scope);
      expect(snapshot.sends).toEqual([]);
      expect(snapshot.receipts[0]).toMatchObject({ operator_label: "Ben", device_label: "Phone" });
      history.synchronizePending(snapshot.sends, 1_000, snapshot.receipts);
      const event = history.events[0];
      expect(event?.kind === "send" && history.showsDeliveryStatus(event.value)).toBe(true);
      expect(event?.kind === "send" && history.isFailedSend(event.value)).toBe(false);
    }
    const request = db.open(DELIVERY_DB, 1);
    const records = await new Promise<unknown[]>(resolve => { request.onsuccess = () => {
      const database = request.result, tx = database.transaction("sends", "readonly"), read = tx.objectStore("sends").getAll();
      tx.oncomplete = () => { database.close(); resolve(read.result); };
    }; });
    expect(JSON.stringify(records)).not.toContain(item.text);
  });
  it("a stale Retry or journal snapshot cannot create another write after confirmation (cas-9dc6)", async () => {
    const { a, b } = journals();
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    await b.read(scope);
    let writes = 0;
    await a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    await a.acknowledge(scope, { client_ref: item.id, notification_id: 99, target: item.target, stamped: true }, fence);
    expect(await b.retry(scope, item.id, fence, item)).toBe("delivered");
    await b.reconcile(scope, [item], [item], fence);
    await b.dispatch(scope, item.id, fence, () => { writes++; return true; });
    expect(writes).toBe(1);
    expect((await b.read(scope)).receipts[0].notification_id).toBe(99);
  });
  it("explicit uncertain Retry retains the wire ref, while concurrent stale retries cannot re-claim it (cas-9dc6)", async () => {
    const { a, b, timeout } = journals();
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    await b.read(scope);
    timeout();
    const retries = await Promise.all([a.retry(scope, item.id, fence, item), b.retry(scope, item.id, fence, item)]);
    expect(retries.filter(value => value === "kept")).toHaveLength(1);
    expect((await a.read(scope)).sends[0].id).toBe(item.id);
    expect(await b.retry(scope, item.id, fence, { ...item, text: "different content" })).toBe("not-saved");
  });
  it("a peer's unconfirmed caption cannot undo the writer's explicit Retry (cas-9dc6 F01)", async () => {
    const { a, b, timeout } = journals();
    const item = send("shared"), peerHistory = new ConversationHistory();
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    peerHistory.restorePending((await b.read(scope)).sends, 1_000);
    timeout();
    expect(await a.retry(scope, item.id, fence, item)).toBe("kept");
    const snapshot = await b.read(scope);
    peerHistory.synchronizePending(snapshot.sends, 1_000, snapshot.receipts);
    await b.reconcile(scope, snapshot.sends, peerHistory.pendingSends(), fence);
    let writes = 0;
    expect(await a.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("written");
    expect(writes).toBe(1);
    expect((await b.read(scope)).sends[0].id).toBe(item.id);
  });
  it("a retry stays dispatchable by a peer if the writer closes before dispatch (cas-9dc6 F01)", async () => {
    const { a, b, timeout } = journals();
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    timeout();
    expect(await a.retry(scope, item.id, fence, item)).toBe("kept");
    let writes = 0;
    expect(await b.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("written");
    expect(writes).toBe(1);
  });
  it("receipt persistence honours credential fences and revocation (cas-9dc6)", async () => {
    const { a } = journals();
    const item = send("shared"), receipt = { client_ref: item.id, notification_id: 99, target: item.target, stamped: true };
    await a.reconcile(scope, [], [item], fence);
    await a.dispatch(scope, item.id, fence, () => true);
    expect(await a.acknowledge(scope, receipt, { ...fence, generation: 2 })).toBe(false);
    await a.purge(scope.hub, fence);
    expect(await a.acknowledge(scope, receipt, fence)).toBe(false);
    expect((await a.read(scope)).receipts).toEqual([]);
  });
  it("two tabs insert different items without overwriting the other snapshot", async () => {
    const { a, b } = journals();
    await Promise.all([a.reconcile(scope, [], [send("a")], fence), b.reconcile(scope, [], [send("b")], fence)]);
    expect((await a.read(scope)).sends.map((row) => row.id).sort()).toEqual(["a", "b"]);
  });
  it("100 simultaneous cross-tab claims authorize exactly one write", async () => {
    const { a, b } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    let writes = 0;
    const outcomes = await Promise.all(Array.from({ length: 100 }, (_, i) => (i % 2 ? a : b).dispatch(scope, "a", fence, () => { writes++; return true; })));
    expect(writes).toBe(1);
    expect(outcomes.filter((outcome) => outcome === "written")).toHaveLength(1);
    expect((await a.read(scope)).sends[0].state).toBe("sending");
  });
  it("a stale held caption from the claiming tab cannot reopen a completed wire claim (cas-9dc6 recovery)", async () => {
    const { a, b } = journals();
    const history = new ConversationHistory();
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    history.restorePending((await a.read(scope)).sends, 1_000);
    const staleCaption = history.pendingSends();
    let writes = 0;
    await a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    const claimed = await a.read(scope);
    await a.reconcile(scope, claimed.sends, staleCaption, fence);
    await b.dispatch(scope, item.id, fence, () => { writes++; return true; });
    expect(writes).toBe(1);
    expect((await b.read(scope)).sends[0].state).toBe("sending");
  });
  it("a later explicit Retry fences an older dispatch even in the same tab (cas-9dc6 recovery)", async () => {
    const { db } = journals();
    let reads = 0, writes = 0;
    let entered!: () => void, resume!: () => void;
    const atFinalCheck = new Promise<void>(resolve => { entered = resolve; });
    const wait = new Promise<void>(resolve => { resume = resolve; });
    const a = new CommanderJournal(db, async () => {
      if (++reads === 2) { entered(); await wait; }
      return fence;
    }, () => 1_000, false);
    const item = send("shared");
    await a.reconcile(scope, [], [item], fence);
    const oldDispatch = a.dispatch(scope, item.id, fence, () => { writes++; return true; });
    await atFinalCheck;
    const claimed = await a.read(scope);
    await a.reconcile(scope, claimed.sends, claimed.sends.map(row => ({ ...row, state: "unconfirmed" })), fence);
    expect(await a.retry(scope, item.id, fence, item)).toBe("kept");
    expect(await a.dispatch(scope, item.id, fence, () => { writes++; return true; })).toBe("written");
    resume();
    await oldDispatch;
    expect(writes).toBe(1);
  });
  it("a tab crash after dispatch leaves the same client_ref unconfirmed and never automatically replays", async () => {
    const { a, make } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    await a.dispatch(scope, "a", fence, () => true);
    const reload = make();
    let writes = 0;
    expect(await reload.dispatch(scope, "a", fence, () => { writes++; return true; })).toBe("unconfirmed");
    expect(writes).toBe(0);
  });
  it("a definite no-write may be held again; an exception remains uncertain", async () => {
    const { a, b } = journals();
    await a.reconcile(scope, [], [send("a"), send("b")], fence);
    expect(await a.dispatch(scope, "a", fence, () => false)).toBe("waiting");
    expect(await b.dispatch(scope, "a", fence, () => true)).toBe("written");
    expect(await a.dispatch(scope, "b", fence, () => { throw Error("uncertain socket outcome"); })).toBe("unconfirmed");
    expect(await b.dispatch(scope, "b", fence, () => true)).toBe("unconfirmed");
  });
  it("cancellation tombstones prevent a stale tab from resurrecting a held send", async () => {
    const { a, b } = journals();
    const item = send("a");
    await a.reconcile(scope, [], [item], fence);
    await b.read(scope);
    await a.reconcile(scope, [item], [], fence);
    await b.reconcile(scope, [item], [{ ...item, text: "stale edit" }], fence);
    expect((await b.read(scope)).sends).toEqual([]);
    expect(await b.dispatch(scope, "a", fence, () => true)).toBe("unconfirmed");
  });
  it("cancellation and dispatch race atomically: cancelling never reports success after a wire claim", async () => {
    const { a, b } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    let writes = 0;
    const [cancelled] = await Promise.all([b.cancel(scope, "a"), a.dispatch(scope, "a", fence, () => { writes++; return true; })]);
    expect(writes).toBe(cancelled ? 0 : 1);
    expect(await b.dispatch(scope, "a", fence, () => { writes++; return true; })).toBe("unconfirmed");
    expect(writes).toBeLessThanOrEqual(1);
  });
  it("a foreign tab cannot re-hold a claimed item even after observing its latest revision", async () => {
    const { a, b } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    await a.dispatch(scope, "a", fence, () => true);
    const rows = (await b.read(scope)).sends;
    await b.reconcile(scope, rows, [{ ...rows[0], state: "held" }], fence);
    expect((await b.read(scope)).sends[0].state).toBe("sending");
  });
  it("expiry persists as not-sent and cannot dispatch on reload", async () => {
    let now = 1_000;
    const { a, make } = journals(() => now);
    await a.reconcile(scope, [], [send("a")], fence);
    now += 120_000;
    let writes = 0;
    await a.dispatch(scope, "a", fence, () => { writes++; return true; });
    expect((await make().read(scope)).sends[0].state).toBe("error");
    expect(writes).toBe(0);
  });
  it("a credential generation change after claim fences the final wire write", async () => {
    const { db } = journals();
    let reads = 0;
    const a = new CommanderJournal(db, async () => ++reads === 1 ? fence : { ...fence, generation: 2 }, () => 1_000, false);
    await a.reconcile(scope, [], [send("a")], fence);
    let writes = 0;
    expect(await a.dispatch(scope, "a", fence, () => { writes++; return true; })).toBe("stale");
    expect(writes).toBe(0);
    expect((await a.read(scope)).sends[0].state).toBe("sending");
  });
  it("a receipt committed while the final credential check awaits prevents the retry wire write (cas-9dc6)", async () => {
    const { db, b } = journals();
    let reads = 0, writes = 0;
    const a = new CommanderJournal(db, async () => {
      if (++reads === 2) await b.acknowledge(scope, { client_ref: 'a', notification_id: 99, target: 'supervisor', stamped: true }, fence);
      return fence;
    }, () => 1_000, false);
    await a.reconcile(scope, [], [send('a')], fence);
    await a.dispatch(scope, 'a', fence, () => { writes++; return true; });
    expect(writes).toBe(0);
    expect((await a.read(scope)).receipts[0].notification_id).toBe(99);
  });
  it("an owner persisting its unconfirmed caption during the final check does not discard the wire claim (cas-9dc6)", async () => {
    const { db } = journals();
    let reads = 0, writes = 0;
    const a = new CommanderJournal(db, async () => {
      if (++reads === 2) {
        const snapshot = await a.read(scope);
        await a.reconcile(scope, snapshot.sends, snapshot.sends.map(send => ({ ...send, state: 'unconfirmed' })), fence);
      }
      return fence;
    }, () => 1_000, false);
    await a.reconcile(scope, [], [send('a')], fence);
    expect(await a.dispatch(scope, 'a', fence, () => { writes++; return true; })).toBe('written');
    expect(writes).toBe(1);
  });
  it("revocation purges private content and fences stale writers, imports and ACKs", async () => {
    const { a, b } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    await a.persistReply(scope, reply, fence);
    await a.purge(scope.hub, fence);
    await b.reconcile(scope, [], [send("b")], fence);
    await b.importLegacy(scope, [send("c")], fence);
    expect(await b.persistReply(scope, reply, fence)).toBe(false);
    expect(await b.read(scope)).toEqual({ sends: [], replies: [], receipts: [] });
  });
  it("a block on a credential the hub accepts again says so, then clears (cas-2904)", async () => {
    const { a, b, db } = journals();
    await a.purge(scope.hub, fence);
    expect(await b.reconcile(scope, [], [send("b")], fence)).toBe("blocked");
    const forgotten = new CommanderJournal(db, async () => undefined, () => 1_000, false);
    expect(await forgotten.readmit(scope, fence)).toBe(false);
    expect(await b.readmit(scope, fence)).toBe(true);
    expect(await b.reconcile(scope, [], [send("b")], fence)).toBe("kept");
    expect(await b.persistReply(scope, reply, fence)).toBe(true);
  });
  it("device and origin scopes cannot read another installation's words", async () => {
    const { a } = journals();
    await a.reconcile(scope, [], [send("a")], fence);
    await a.persistReply(scope, reply, fence);
    expect(await a.read({ ...scope, device: "new-key-device" })).toEqual({ sends: [], replies: [], receipts: [] });
    expect(await a.read({ ...scope, baseUrl: "https://another.example" })).toEqual({ sends: [], replies: [], receipts: [] });
  });
  it("a committed reply is durable before ACK authorization and dedupes after lost ACK", async () => {
    const { a, make } = journals();
    const mixed = { ...reply, reply_to: 41, answered_ids: [39, 40] };
    expect(await a.persistReply(scope, { ...mixed, answered_ids: [-1] }, fence)).toBe(false);
    expect(await a.persistReply(scope, mixed, fence)).toBe(true);
    const reload = make();
    expect((await reload.read(scope)).replies[0].reply).toMatchObject(mixed);
    expect(await reload.persistReply(scope, mixed, fence)).toBe(true);
    expect(await reload.persistReply(scope, { ...reply, message: "conflicting replay" }, fence)).toBe(false);
    const stored = (await reload.read(scope)).replies;
    expect(stored).toHaveLength(1);
    expect(stored[0].reply.message).toBe("Reply");
    expect(await a.persistReply(scope, { ...reply, notification_id: 9_001, reply_to: null, kind: "progress" }, fence)).toBe(true);
  });
  it("a reply waiting behind a busy writer commits before authorizing ACK even after five seconds (cas-c641)", async () => {
    const { a, db, make } = journals();
    await a.read(scope);
    const peer = await new Promise<IDBDatabase>((resolve) => { const request = db.open(DELIVERY_DB, 1); request.onsuccess = () => resolve(request.result); });
    const busy = peer.transaction("replies", "readwrite");
    let release = false;
    const hold = () => { if (!release) busy.objectStore("replies").get("peer").onsuccess = hold; };
    hold();
    const finished = new Promise<void>(resolve => { busy.oncomplete = () => resolve(); });
    let queued!: () => void;
    const waiting = new Promise<void>(resolve => { queued = resolve; });
    const transact = IDBDatabase.prototype.transaction;
    vi.spyOn(IDBDatabase.prototype, "transaction").mockImplementation(function(this: IDBDatabase, names, mode, options) {
      const tx = transact.call(this, names, mode, options);
      if (Array.isArray(names) && names.includes("removals")) queued();
      return tx;
    });
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    let authorized = false;
    const backlog = Array.from({ length: 24 }, (_, index) => ({ ...reply, notification_id: reply.notification_id + index }));
    const persisted = Promise.all(backlog.map(item => a.persistReply(scope, item, fence))).then(saved => { authorized = saved.some(Boolean); return saved; });
    try {
      await waiting;
      await vi.advanceTimersByTimeAsync(6_000);
      expect(authorized, "no ACK before the queued write commits").toBe(false);
      release = true;
      await finished;
      expect(await persisted, "a busy browser must not discard valid pending replies").toEqual(backlog.map(() => true));
      expect((await make().read(scope)).replies.map(row => row.reply.notification_id).sort()).toEqual(backlog.map(item => item.notification_id).sort());
    } finally {
      release = true;
      await finished;
      peer.close(); a.close();
      vi.useRealTimers(); vi.restoreAllMocks();
    }
  });
  it("storage failure withholds ACK while large replies survive reload", async () => {
    const a = new CommanderJournal(undefined, async () => fence, () => 1_000, false);
    expect(await a.reconcile(scope, [], [send("a")], fence)).toBe("not-saved");
    expect(a.storageFailure).toBeTruthy();
    expect(await a.dispatch(scope, "a", fence, () => { throw Error("must not write"); })).toBe("not-saved");
    expect(await a.persistReply(scope, reply, fence)).toBe(false);
    const { b } = journals();
    expect(await b.reconcile(scope, [], [{ ...send("a"), text: "x".repeat(65_000) }], fence)).toBe("too-long");
    const message = "世界🌍".repeat(20_000);
    expect(await b.persistReply(scope, { ...reply, message }, fence)).toBe(true);
    expect((await b.read(scope)).replies[0].reply.message).toBe(message);
  });
  it("legacy import is commit-once, converting on-wire state to unconfirmed", async () => {
    const { a, b } = journals();
    const item = { ...send("a"), state: "sending" as const };
    await Promise.all([a.importLegacy(scope, [item], fence), b.importLegacy(scope, [item], fence)]);
    const rows = (await a.read(scope)).sends;
    expect(rows).toHaveLength(1);
    expect(rows[0].state).toBe("unconfirmed");
    await a.reconcile(scope, rows, [], fence);
    await b.importLegacy(scope, [item], fence);
    expect((await a.read(scope)).sends).toEqual([]);
  });
  const dispatchAll = async (journal: CommanderJournal, ids: string[]) => {
    const wire: string[] = [];
    for (const id of ids) await journal.dispatch(scope, id, fence, () => { wire.push(id); return true; });
    return wire;
  };
  it("refuses the 21st held send and dispatches all 20 already accepted, oldest first (cas-658c65f5)", async () => {
    const { a, b, make } = journals();
    const ids = Array.from({ length: 21 }, (_, index) => `m${index}`);
    const results: string[] = [];
    for (const [index, id] of ids.entries()) results.push(await a.reconcile(scope, [], [{ ...send(id), at: 1_000 + index }], fence));
    expect(results).toEqual([...Array(20).fill("kept"), "full"]);
    expect(await b.reconcile({ ...scope, database_id: "db-b" }, [], [send("other")], fence), "the limit is per conversation").toBe("kept");
    expect(await a.reconcile(scope, [send("m19")], [send("m19-edited"), send("extra")], fence), "a refusal writes nothing").toBe("full");
    expect(await a.reconcile(scope, [send("m19")], [{ ...send("m19-edited"), at: 1_019 }], fence), "an edit takes its original's place").toBe("kept");
    expect(await dispatchAll(make(), ["m20"]), "a refused send has nothing to dispatch").toEqual([]);
    const restored = (await make().read(scope)).sends.map(({ id }) => id);
    expect(restored).toEqual([...ids.slice(0, 19), "m19-edited"]);
    expect(await dispatchAll(make(), restored)).toEqual(restored);
    await a.acknowledge(scope, { client_ref: "m0", notification_id: 99, target: "supervisor", stamped: true }, fence);
    expect(await a.reconcile(scope, [], [send("m20")], fence), "a delivery frees a place").toBe("kept");
  });
  it("refuses a send past the byte cap without displacing or freezing the kept one (cas-658c65f5)", async () => {
    const { a, make } = journals();
    const large = (id: string, length = 33_000) => ({ ...send(id), text: "x".repeat(length) });
    const room = 64_000 - JSON.stringify([large("first"), large("fits", 0)]).length;
    expect(await a.reconcile(scope, [], [large("first")], fence)).toBe("kept");
    expect(await a.reconcile(scope, [], [large("second")], fence)).toBe("full");
    expect(await a.reconcile(scope, [], [large("fits", room + 1)], fence)).toBe("full");
    expect(await a.reconcile(scope, [], [large("fits", room)], fence)).toBe("kept");
    expect(await dispatchAll(make(), ["first", "second", "fits"])).toEqual(["first", "fits"]);
    expect((await a.read(scope)).sends.map(({ id, state }) => [id, state]), "settling may grow past the cap").toEqual([["first", "sending"], ["fits", "sending"]]);
  });
  it.each([63_996, 63_997])("imports a %i-character legacy queue whole, so its held send still dispatches (cas-658c65f5)", async (length) => {
    const { a, b, make } = journals();
    const queue = [{ ...send("on-wire"), state: "sending" as const, text: "" }, send("waiting")];
    queue[0].text = "x".repeat(length - JSON.stringify(queue).length);
    expect(JSON.stringify(queue)).toHaveLength(length);
    const put = IDBObjectStore.prototype.put;
    const full = vi.spyOn(IDBObjectStore.prototype, "put").mockImplementationOnce(function (this: IDBObjectStore, value, key) {
      queueMicrotask(() => this.transaction.abort());
      return put.call(this, value, key);
    });
    expect(await a.importLegacy(scope, queue, fence), "the caller must keep the originals").toBe("not-saved");
    full.mockRestore();
    expect((await b.read(scope)).sends, "an aborted move leaves no partial copy").toEqual([]);
    expect(await a.importLegacy(scope, queue, fence)).toBe("kept");
    expect((await b.read(scope)).sends.map(({ id, state }) => [id, state])).toEqual([["on-wire", "unconfirmed"], ["waiting", "held"]]);
    expect(await dispatchAll(make(), ["on-wire", "waiting"])).toEqual(["waiting"]);
  });
});

async function seedRows(factory: IDBFactory, rows: { sends?: unknown[]; replies?: unknown[] }) {
  const db = await new Promise<IDBDatabase>((resolve) => { const open = factory.open(DELIVERY_DB, 1); open.onsuccess = () => resolve(open.result); });
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(["sends", "replies"], "readwrite");
    for (const name of ["sends", "replies"] as const) for (const row of rows[name] ?? []) tx.objectStore(name).put(row);
    tx.oncomplete = () => resolve(); tx.onabort = () => reject(tx.error);
  }); db.close();
}

describe("journal privacy and immutable replay", () => {
  it("drops malformed stored rows without exposing or dispatching their payload", async () => {
    const { a, db } = journals(); await a.read(scope);
    await seedRows(db, { sends: [{ key: "corrupt", send: send("corrupt"), revision: 1, updatedAt: 1_000 }], replies: [{ key: "bad-reply", scope, reply: { ...reply, message: 1 }, persistedAt: 1_000 }] });
    expect(await a.read(scope)).toEqual({ sends: [], replies: [], receipts: [] });
    expect(await a.scopes({ id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device } as never)).toEqual([]);
  });
  it("deletes private payloads past retention when a quiet journal is reopened", async () => {
    let now = 1_000; const { a, make } = journals(() => now);
    await a.reconcile(scope, [], [send("old")], fence); await a.persistReply(scope, reply, fence);
    now += 91 * 24 * 60 * 60 * 1_000;
    expect(await make().read(scope)).toEqual({ sends: [], replies: [], receipts: [] });
  });
  it("live/history defaults dedupe but changed attachments cannot authorize an ACK", async () => {
    const { a } = journals(); expect(await a.persistReply(scope, reply, fence)).toBe(true);
    const live = JSON.parse(JSON.stringify({ ...reply, kind: "answer", attachments: [], operator_label: null }));
    expect(await a.persistReply(scope, live, fence)).toBe(true);
    expect(await a.persistReply(scope, { ...reply, operator_label: 17 } as unknown as typeof reply, fence)).toBe(false);
    expect(await a.persistReply(scope, { ...reply, attachments: [{ artifact_id: "art-other", name: "changed", mime: "text/plain", size_bytes: 1, sha256: "a".repeat(64) }] }, fence)).toBe(false);
    expect((await a.read(scope)).replies).toHaveLength(1);
  });
  it("keeps notices out of the reply journal, including resolution frames (cas-b113)", async () => {
    const { a, make } = journals();
    for (const resolved of [false, true]) {
      expect(await a.persistReply(scope, { ...reply, notice: { source: "relay-watchdog", subject: 7, resolved } }, fence)).toBe(false);
    }
    expect(await a.persistReply(scope, reply, fence)).toBe(true);
    expect((await make().read(scope)).replies.map(row => row.reply.message)).toEqual(["Reply"]);
  });
  it("removes old journaled notices before restore or cross-tab synchronization (cas-b113)", async () => {
    const { a, make, db } = journals();
    await a.persistReply(scope, reply, fence);
    const oldRows = [false, true].map((resolved, i) => {
      const notification_id = 100 + i;
      return { key: [scope.hub, scope.database_id, notification_id], scope,
        reply: { ...reply, notification_id, message: "Never reached it", kind: "blocker", notice: { source: "relay-watchdog", subject: 7, resolved } }, persistedAt: 1_000 };
    });
    await seedRows(db, { replies: oldRows });
    const reload = make();
    expect((await reload.read(scope)).replies.map(row => row.reply.message)).toEqual(["Reply"]);
    expect((await a.read(scope)).replies).toHaveLength(1);
    await seedRows(db, { replies: oldRows.map(row => ({ ...row, scope: { ...scope, session: "notice-only" },
      key: [scope.hub, "notice-only", row.reply.notification_id] })) });
    expect(await reload.scopes({ id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device } as never)).toEqual([scope]);
    const request = db.open(DELIVERY_DB, 1);
    const records = await new Promise<unknown[]>(resolve => { request.onsuccess = () => {
      const database = request.result, tx = database.transaction("replies", "readonly"), read = tx.objectStore("replies").getAll();
      tx.oncomplete = () => { database.close(); resolve(read.result); };
    }; });
    expect(JSON.stringify(records)).not.toContain("Never reached it");
  });
  it("all replies remain durable beyond one write batch even when all timestamps tie", async () => {
    const { a, db, make } = journals();
    await a.read(scope);
    await seedRows(db, { replies: Array.from({ length: 400 }, (_, index) => {
      const notification_id = 101 + index;
      return { key: [scope.hub, scope.database_id, notification_id], scope,
        reply: { ...reply, notification_id }, persistedAt: 1_000 } satisfies StoredReply;
    }) });
    const existing = (await a.read(scope)).replies;
    expect(existing).toHaveLength(400);
    expect(existing.every(row => row.persistedAt === 1_000)).toBe(true);
    expect(await a.persistReply(scope, { ...reply, notification_id: 9 }, fence)).toBe(true);
    const reload = make();
    const rows = (await reload.read(scope)).replies;
    expect(rows).toHaveLength(401);
    expect(rows.find(row => row.reply.notification_id === 9)).toMatchObject({ persistedAt: 1_000 });
    a.close(); reload.close();
  });
  it("keeps paired progress and sends across account enrollment", async () => {
    const { a, b } = journals();
    const machine = { id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device, accountEnrollment: {
      state: "enrolled", account_id: "operator", relay_device_id: "relay", grant_generation: "1",
      feed_generation: "2", epoch: "3", verified_at: "2026-12-23T02:34:01Z",
    } } as import("./types").StoredMachine;
    const enrolled = deliveryScope(machine, scope.session, scope.database_id);
    expect(await a.reconcile(scope, [], [send("pending")], fence)).toBe("kept");
    expect(await a.persistReply(enrolled, { ...reply, kind: "progress" }, fence)).toBe(true);
    expect(await b.scopes(machine)).toEqual([scope]);
    expect(await b.read(scope)).toMatchObject({ replies: [{ reply: { kind: "progress" } }], sends: [{ id: "pending" }] });
  });
});
