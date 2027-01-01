import { IDBFactory } from "fake-indexeddb";
import { CommanderJournal } from "../commander-journal";
import { describe, expect, it } from "vitest";
import { inboxThreads, projectInboxEvent } from "./projection";
import { IndexedDbInboxStore, type InboxEvent } from "./store";

let sequence = 0;
function event(plaintext: unknown, overrides: Partial<InboxEvent> = {}): InboxEvent {
  sequence += 1;
  return {
    accountId: "acct",
    feedGeneration: "1",
    sequence: String(sequence),
    eventId: `evt-${sequence}`,
    scope: "session",
    producerKind: "principal",
    hubId: "hub-1",
    projectId: "p1",
    sessionId: "s_x",
    keyEpoch: "1",
    digest: "sha256:x",
    storedAt: "2026-10-05T19:00:00Z",
    expiresAt: "2027-01-03T19:00:00Z",
    plaintext,
    verification: "verified",
    failure: null,
    acked: true,
    ...overrides,
  };
}

function hubTurn(snapshot: Record<string, unknown>) {
  return { type: "cas.operator.turn", v: 1, event_id: "e", session_name: "cas-src-quiet-hawk-74", snapshot };
}

describe("inbox projection", () => {
  it("replays terminal questions followed by mirrored answers once in cloud feed order (cas-5c89)", () => {
    const question = event(hubTurn({ prompt_id: 811, source: "terminal", target: "terminal-history", prompt: "What changed?", operator: null }));
    const answer = event(hubTurn({
      prompt_id: 812, source: "supervisor", target: "operator", kind: "answer", recipient_device_id: "*",
      prompt: JSON.stringify({ schema_version: 2, reply_to: 811, answered_ids: [809, 810], message: "**Two fixes landed.**", summary: "Two fixes", device_id: "*", kind: "answer", attachments: [] }),
    }));
    const turns = inboxThreads([answer, question, answer, question], "hub-1").get("cas-src-quiet-hawk-74");
    expect(turns).toMatchObject([
      { kind: "message", notificationId: 811, text: "What changed?", deviceId: "terminal", operatorLabel: "Terminal" },
      { kind: "reply", notificationId: 812, message: "**Two fixes landed.**", summary: "Two fixes", replyTo: 811, deviceId: "*", turnKind: "answer" },
    ]);
    expect(turns?.[1]).toMatchObject({ answeredIds: [809, 810] });
  });

  it("keeps JSON typed by an operator and plain supervisor replies as text (cas-5c89)", () => {
    const json = '{"message":"operator typed JSON","reply_to":123}';
    const literal = "<cas-message-quiet/>\nExplain this line";
    expect(projectInboxEvent(event(hubTurn({ prompt_id: 2, source: "terminal", target: "terminal-history", prompt: literal }))))
      .toMatchObject({ kind: "message", text: literal });
    expect(projectInboxEvent(event(hubTurn({ prompt_id: 3, source: "terminal", target: "terminal-history", prompt: json }))))
      .toMatchObject({ kind: "message", text: json });
    expect(projectInboxEvent(event(hubTurn({ prompt_id: 4, target: "operator", prompt: json }))))
      .toMatchObject({ kind: "reply", message: json, replyTo: null });
  });

  it("maps a supervisor reply to the hub history's notification id", () => {
    const body = "Merged. Literal <cas-message-quiet/>";
    const turn = projectInboxEvent(
      event(
        hubTurn({
          prompt_id: 812,
          source: "supervisor",
          target: "operator",
          prompt: `[CAS reply: in thread with notification_id=811]\r\n<cas-message-quiet/>\r\n${body}`,
          summary: "merge",
          kind: "answer",
          created_at: "2026-10-05T18:59:00Z",
          factory_session: "cas-src-quiet-hawk-74",
          recipient_device_id: "phone",
          acknowledge_prompt_id: 811,
          attachments: [],
        }),
      ),
    );
    expect(turn).toMatchObject({
      kind: "reply",
      notificationId: 812,
      message: body,
      replyTo: 811,
      session: "cas-src-quiet-hawk-74",
      turnKind: "answer",
      at: "2026-10-05T18:59:00Z",
    });
  });

  it("maps an operator message and a queued offline command", () => {
    expect(
      projectInboxEvent(
        event(hubTurn({ prompt_id: 5, source: "commander:Alice@phone", target: "supervisor", prompt: "go", factory_session: "s", operator: { operator: "Alice", device_id: "phone", verified: true } })),
      ),
    ).toMatchObject({ kind: "message", notificationId: 5, text: "go", deviceId: "phone", operatorLabel: "Alice" });
    expect(
      projectInboxEvent(
        event({
          type: "cas.operator.turn",
          v: 1,
          event_id: "h",
          session_name: "s",
          snapshot: { source: "commander:dev-1", target: "supervisor", prompt: "later", factory_session: "s", command_id: "cmd-1", created_at: "t" },
        }),
      ),
    ).toMatchObject({ kind: "command", commandId: "cmd-1", text: "later", deviceId: "dev-1" });
  });

  it("never projects unverified rows, observer notices or unknown shapes", () => {
    expect(projectInboxEvent(event(hubTurn({ prompt_id: 1, target: "operator", factory_session: "s" }), { verification: "unverified", plaintext: null }))).toBeNull();
    expect(projectInboxEvent(event({ type: "psc.operator.machine_presence" }, { scope: "machine", producerKind: "cloud_observer" }))).toBeNull();
    expect(projectInboxEvent(event({ type: "something.else", v: 1 }))).toBeNull();
    expect(projectInboxEvent(event(hubTurn({ target: "operator", factory_session: "s" })))).toBeNull();
  });

  it("groups one machine's turns by session in feed order and drops duplicates", () => {
    const reply = hubTurn({ prompt_id: 9, target: "operator", prompt: "r", factory_session: "a" });
    const events = [
      event(hubTurn({ prompt_id: 7, target: "operator", prompt: "first", factory_session: "a" })),
      event(hubTurn({ prompt_id: 8, target: "operator", prompt: "other", factory_session: "b" })),
      event(reply, { eventId: "original" }),
      event(reply, { eventId: "original" }),
      event(hubTurn({ ...reply.snapshot, database_id: "other" })),
      event(hubTurn({ prompt_id: 10, target: "operator", prompt: "elsewhere", factory_session: "a" }), { hubId: "hub-2" }),
    ];
    const threads = inboxThreads(events, "hub-1");
    expect([...threads.keys()]).toEqual(["a", "b"]);
    expect(threads.get("a")!.map((turn) => (turn.kind === "reply" ? turn.notificationId : 0))).toEqual([7, 9, 9]);
  });

  it("keeps the local reply and feed receipt when replay beats installation enrollment", async () => {
    const db = new IDBFactory(), fence = { credentialId: "one", generation: 1 };
    const journal = new CommanderJournal(db, async () => fence, Date.now, false);
    const local = { hub: "hub-1", baseUrl: "https://hub.example", device: "phone", session: "s", databaseId: "db" };
    const scope = { ...local, accountState: "enrolled" as const, accountId: "acct" };
    const reply = { notification_id: 9, message: "Answer", summary: "", device_id: "phone", reply_to: null };
    await journal.persistReply(local, reply, fence);
    const [receipt] = await journal.commitEvents([event(hubTurn({ database_id: "db", prompt_id: 9, factory_session: "s", target: "operator", prompt: reply.message }))]);
    expect((await journal.read(scope)).replies).toMatchObject([{ reply }]);
    expect(inboxThreads(await journal.retainedEvents([receipt]), local.hub).get("s")).toMatchObject([{ message: reply.message }]);
    await journal.forgetAccount("acct");
    expect((await journal.read(scope)).replies).toMatchObject([{ reply }]);
  });

  it("restores a split UTF-8 turn only from a complete verified route and fences late replay after removal", async () => {
    const prompt = "界".repeat(32_000) + " Last line.";
    const bytes = new TextEncoder().encode(JSON.stringify({ database_id: "db", event_id: "original", factory_session: "s", prompt_id: 42, target: "operator", prompt }));
    const parts = [0, 1, 2].map(index => event({ type: "cas.operator.part", v: 1, event_id: "original", index, count: 3,
      bytes: Buffer.from(bytes.subarray(index * 32768, (index + 1) * 32768)).toString("base64url") },
      { eventId: "original_part_0000000" + index }));
    expect(inboxThreads([parts[0], { ...parts[1], verification: "unverified" }, parts[2]], "hub-1").size).toBe(0);
    expect(inboxThreads([parts[2], parts[0], parts[1], parts[0]], "hub-1").get("s")).toMatchObject([{ message: prompt, eventId: "original", databaseId: "db" }]);
    const db = new IDBFactory(), fence = { credentialId: "rotated", generation: 3 };
    const journal = () => new CommanderJournal(db, async () => fence, () => 1000, false);
    const first = journal();
    first.inboxBeforePurge = async hub => inboxThreads(parts, hub).get("s")!;
    await first.purge("hub-1", fence);
    const next = event(hubTurn({ database_id: "db", prompt_id: 43, target: "operator", prompt: "new" }));
    const other = event(hubTurn({ database_id: "db", prompt_id: 42, target: "operator", prompt: "other" }), { hubId: "other" });
    const writer = journal(), inbox = new IndexedDbInboxStore(db, "inbox", writer);
    const old = event(hubTurn({ database_id: "db", prompt_id: 42, target: "operator", prompt: "removed" }));
    await inbox.commitPage({ accountId: "acct", feedGeneration: "1", cursor: "50", intervals: [], events: [...parts, old, next, other] });
    const legacy = new IndexedDbInboxStore(db, "inbox");
    const stored = await legacy.events("acct", "1");
    expect(stored.map(row => row.eventId)).toEqual([next.eventId, other.eventId]);
    expect(stored.every(row => !row.plaintext)).toBe(true);
    expect(await journal().retainedEvents(stored)).toEqual([next, other]);
    expect(await journal().retainedEvents([...parts, next, other])).toEqual([next, other]);
    await inbox.wipe("acct");
    expect(await journal().retainedEvents(stored)).toEqual([]);
  });
});
