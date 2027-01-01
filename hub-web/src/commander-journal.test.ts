import { IDBFactory, IDBDatabase } from "fake-indexeddb";
import { describe, expect, it, vi } from "vitest";
import { CommanderJournal, deliveryScope, DELIVERY_DB, scopeKey, type CredentialFence, type DeliveryScope, type StoredReply } from "./commander-journal";
import type { PendingSend } from "./conversation-store";
import { ConversationHistory, RECEIPT_TIMEOUT_MS } from "./conversation-history";

const scope: DeliveryScope = { hub: "hub-a", baseUrl: "https://hub.example", device: "phone", session: "session-a" };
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
      const database = request.result, tx = database.transaction("blocks", "readonly"), read = tx.objectStore("blocks").getAll();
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
      const database = request.result, tx = database.transaction("blocks", "readonly"), read = tx.objectStore("blocks").getAll();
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
      if (Array.isArray(names) && names.includes("blocks")) queued();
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
  it("failed storage withholds ACK and the send limit does not truncate replies", async () => {
    const a = new CommanderJournal(undefined, async () => fence, () => 1_000, false);
    expect(await a.reconcile(scope, [], [send("a")], fence)).toBe("not-saved");
    expect(a.storageFailure).toBeTruthy();
    expect(await a.dispatch(scope, "a", fence, () => { throw Error("must not write"); })).toBe("not-saved");
    expect(await a.persistReply(scope, reply, fence)).toBe(false);
    const { b } = journals();
    expect(await b.reconcile(scope, [], [{ ...send("a"), text: "x".repeat(65_000) }], fence)).toBe("too-long");
    const message = "界".repeat(65_536) + " Final line.";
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
});

async function seedRows(factory: IDBFactory, rows: { sends?: unknown[]; replies?: unknown[]; blocks?: unknown[] }) {
  const db = await new Promise<IDBDatabase>((resolve) => { const open = factory.open(DELIVERY_DB, 1); open.onsuccess = () => resolve(open.result); });
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(["sends", "replies", "blocks"], "readwrite");
    for (const name of ["sends", "replies", "blocks"] as const) for (const row of rows[name] ?? []) tx.objectStore(name).put(row);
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
      return { key: JSON.stringify([JSON.stringify([scope.hub, scope.baseUrl, scope.device, scope.session]), notification_id]), scope,
        reply: { ...reply, notification_id, message: "Never reached it", kind: "blocker", notice: { source: "relay-watchdog", subject: 7, resolved } }, persistedAt: 1_000 };
    });
    await seedRows(db, { replies: oldRows });
    const reload = make();
    expect((await reload.read(scope)).replies.map(row => row.reply.message)).toEqual(["Reply"]);
    expect((await a.read(scope)).replies).toHaveLength(1);
    await seedRows(db, { replies: oldRows.map(row => ({ ...row, scope: { ...scope, session: "notice-only" },
      key: JSON.stringify([JSON.stringify([scope.hub, scope.baseUrl, scope.device, "notice-only"]), row.reply.notification_id]) })) });
    expect(await reload.scopes({ id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device } as never)).toEqual([scope]);
    const request = db.open(DELIVERY_DB, 1);
    const records = await new Promise<unknown[]>(resolve => { request.onsuccess = () => {
      const database = request.result, tx = database.transaction("replies", "readonly"), read = tx.objectStore("replies").getAll();
      tx.oncomplete = () => { database.close(); resolve(read.result); };
    }; });
    expect(JSON.stringify(records)).not.toContain("Never reached it");
  });
  it("the newly committed reply remains durable at the cap even when all timestamps tie", async () => {
    const { a, db, make } = journals();
    await a.read(scope);
    await seedRows(db, { replies: Array.from({ length: 400 }, (_, index) => {
      const notification_id = 101 + index;
      return { key: JSON.stringify([scopeKey(scope), notification_id]), scope,
        reply: { ...reply, notification_id }, persistedAt: 1_000 } satisfies StoredReply;
    }) });
    const existing = (await a.read(scope)).replies;
    expect(existing).toHaveLength(400);
    expect(existing.every(row => row.persistedAt === 1_000)).toBe(true);
    expect(await a.persistReply(scope, { ...reply, notification_id: 9 }, fence)).toBe(true);
    const reload = make();
    const rows = (await reload.read(scope)).replies;
    expect(rows).toHaveLength(400);
    expect(rows.find(row => row.reply.notification_id === 9)).toMatchObject({ persistedAt: 1_000 });
    a.close(); reload.close();
  });
  it("keeps verified history through legacy catalog refresh and consumes a rotated v1 purge before readmission", async () => {
    const { a, db, make } = journals();
    const machine = { id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device, credentialId: fence.credentialId } as import("./types").StoredMachine;
    const session = { name: scope.session, supervisor: "supervisor", workers: [], liveness: "live" as const, cloud_project_id: "canonical" };
    const origin = { ...session, database_id: "original", operator_feed_id: "feed" };
    await a.catalog(machine, [origin], true);
    await a.persistReply(deliveryScope(machine, session.name, origin), reply, fence);
    const other = { ...scope, hub: "unrelated" };
    await a.persistReply(other, reply, fence);
    const reload = make();
    const [saved] = await reload.catalog(machine, [session], false);
    expect(saved).toEqual({ ...session, earlierDatabaseId: "original" });
    expect(await reload.catalog(machine, [origin], false)).toEqual([origin]);
    const history = new ConversationHistory();
    const rows = (await reload.read(scope)).replies;
    const legacy = { ...rows[0], scope };
    reload.restore(history, saved, [legacy, rows[0]], []);
    expect(history.events).toHaveLength(0);
    expect(history.earlierSessions()[0].events).toHaveLength(1);
    history.resetOrigin();
    reload.restore(history, origin, [legacy, rows[0]], []);
    expect(history.events).toHaveLength(1);
    expect(history.earlierSessions()).toHaveLength(0);
    history.resetOrigin();
    const inbox = { kind: "reply" as const, session: session.name, hubId: scope.hub, sessionId: "s", projectId: "feed",
      databaseId: "original", notificationId: 43, message: "Inbox only", summary: "", replyTo: null, deviceId: scope.device,
      eventId: "e", sequence: "1", at: new Date(2_000).toISOString(), attachments: [] };
    const detached = { ...origin, operator_feed_id: undefined };
    reload.restore(history, detached, [legacy, ...rows], [inbox, { ...inbox, databaseId: "other" }]);
    reload.restore(history, detached, [{ ...rows[0], persistedAt: 3000, reply: { ...reply, notification_id: 40, message: "Older page" } }], []);
    expect(history.events).toHaveLength(0);
    expect(history.earlierSessions()[0].events.map(row => row.kind === "reply" && row.value.message)).toEqual(["Older page", "Reply", "Inbox only"]);
    history.receive(reply);
    reload.restore(history, detached, rows, [inbox]);
    expect(history.events).toHaveLength(1);
    expect(history.earlierSessions()[0].events.map(row => row.kind === "reply" && row.value.message)).toEqual(["Older page", "Inbox only"]);
    history.resetOrigin();
    reload.restore(history, { ...origin, database_id: "replacement" }, rows, [inbox, { ...inbox, databaseId: undefined }]);
    expect(history.events).toHaveLength(0);
    expect(history.earlierSessions()[0].events).toHaveLength(1);
    await seedRows(db, { blocks: [{ key: JSON.stringify(["revoked", scope.hub, "rotated"]), credentialId: "rotated" }] });
    reload.onPurge = async () => { throw Error("inbox cleanup interrupted"); };
    await expect(reload.read(scope)).rejects.toThrow("interrupted");
    const retry = make();
    retry.onPurge = vi.fn(async () => {});
    expect((await retry.read(scope)).replies).toHaveLength(0);
    expect(retry.onPurge).toHaveBeenCalledWith(scope.hub);
    expect((await retry.read(other)).replies).toHaveLength(1);
    await seedRows(db, { replies: [{ ...legacy, key: JSON.stringify([scopeKey(scope), 42]) }] });
    expect((await make().read(scope)).replies).toHaveLength(0);
    const source = deliveryScope(machine, session.name, origin);
    expect(await retry.persistReply(source, reply, fence)).toBe(false);
    expect(await retry.persistReply(source, { ...reply, notification_id: 44 }, fence)).toBe(true);
    const replacement = { ...origin, database_id: "replacement" };
    await retry.catalog(machine, [replacement], true);
    expect(await retry.persistReply(deliveryScope(machine, session.name, replacement), reply, fence)).toBe(true);
  });
  it("uses the original date after a v1-only removal and accepts fresh replies with or without database IDs", async () => {
    const { a, make, db } = journals();
    await a.read(scope);
    await seedRows(db, { blocks: [{ key: JSON.stringify(["revoked", scope.hub, "old"]), credentialId: "old" }] });
    for (const origin of [scope, { ...scope, databaseId: "newly-qualified" }]) {
      const journal = make();
      const old = { ...reply, at: new Date(500).toISOString() };
      expect(await journal.persistReply(origin, old, fence)).toBe(false);
      expect(journal.wasRemoved(scope.hub, origin.databaseId, 42, old.at)).toBe(true);
      const fresh = { ...reply, at: new Date(2000).toISOString(), message: "New" };
      expect(await journal.persistReply(origin, fresh, fence)).toBe(true);
      expect(journal.wasRemoved(scope.hub, origin.databaseId, 42, fresh.at)).toBe(false);
    }
  });
  it("imports only this installation’s old sends and keeps unresolved text without dispatching", async () => {
    const { a, make, db } = journals();
    await a.read(scope);
    const other = { ...scope, hub: "other" };
    const row = (s: DeliveryScope) => ({ scope: s, key: JSON.stringify([scopeKey(s), "held"]), send: send("held"), revision: 1, updatedAt: 1000 });
    await seedRows(db, { sends: [row(scope), row(other)] });
    const current = { ...scope, databaseId: "new" };
    expect(await make().read(current)).toMatchObject({ sends: [], recoverable: [{ text: "message held", state: "error" }] });
    const remaining = await new Promise<unknown[]>(resolve => {
      const request = db.open(DELIVERY_DB, 1);
      request.onsuccess = () => {
        const read = request.result.transaction("sends").objectStore("sends").getAll();
        read.onsuccess = () => { resolve(read.result); request.result.close(); };
      };
    });
    expect(remaining).toEqual([row(other)]);
    const write = vi.fn(() => true);
    await a.dispatch(scope, "held", fence, write);
    expect(write).not.toHaveBeenCalled();
  });
  it("adopts this installation on enrollment and keeps held sends away from v1 and a replacement database", async () => {
    const { a, db, make } = journals();
    const machine = { id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device, credentialId: fence.credentialId } as import("./types").StoredMachine;
    const owner = { name: scope.session, supervisor: "supervisor", workers: [], liveness: "live" as const, database_id: "original" };
    const local = deliveryScope(machine, scope.session, owner);
    await a.catalog(machine, [owner], true);
    expect(await a.persistReply(local, reply, fence)).toBe(true);
    await a.reconcile(local, [], [send("held"), send("sent")], fence);
    await a.acknowledge(local, { client_ref: "sent", notification_id: 41, stamped: true, target: "supervisor" }, fence);
    machine.accountEnrollment = { state: "enrolled", account_id: "mine", relay_device_id: "relay",
      grant_generation: "1", feed_generation: "1", epoch: "1", verified_at: "now" };
    const enrolled = deliveryScope(machine, scope.session, owner);
    expect(await a.catalog(machine, [{ ...owner, database_id: undefined }], false)).toMatchObject([{ earlierDatabaseId: "original" }]);
    expect((await a.read(local)).replies).toHaveLength(0);
    await seedRows(db, { blocks: [{ key: JSON.stringify(["revoked", "unrelated", "v1"]), credentialId: "v1" }] });
    const reload = make();
    expect(await reload.read(enrolled)).toMatchObject({ replies: [{ reply }], sends: [send("held")], receipts: [{ client_ref: "sent" }] });
    expect(await reload.read({ ...enrolled, accountId: "other" })).toEqual({ replies: [], sends: [], receipts: [] });
    const replacement = { ...enrolled, databaseId: "replacement" };
    await reload.catalog(machine, [{ ...owner, database_id: replacement.databaseId }], true);
    expect((await reload.read(replacement)).sends).toEqual([]);
    const write = vi.fn(() => true);
    expect(await reload.dispatch(replacement, "held", fence, write)).toBe("unconfirmed");
    expect(await reload.dispatch(enrolled, "held", fence, write)).toBe("unconfirmed");
    expect(write).not.toHaveBeenCalled();
    await reload.catalog(machine, [owner], true);
    expect(await reload.dispatch(enrolled, "held", fence, write)).toBe("written");
    expect(write).toHaveBeenCalledTimes(1);
  });
  it("incomplete account enrollment fails closed", async () => {
    const { a } = journals();
    const machine = { id: scope.hub, baseUrl: scope.baseUrl, deviceId: scope.device, accountEnrollment: { state: "enrolled", account_id: "next-account" } };
    const future = deliveryScope(machine as never, scope.session);
    expect(await a.reconcile(future, [], [send("future")], fence)).toBe("not-saved");
    expect(await a.persistReply(future, reply, fence)).toBe(false);
    expect(await a.dispatch(future, "future", fence, () => { throw Error("must not send"); })).toBe("stale");
    expect(await a.read(future)).toEqual({ sends: [], replies: [], receipts: [] });
  });
});
