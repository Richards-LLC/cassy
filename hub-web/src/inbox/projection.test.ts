import { describe, expect, it } from "vitest";
import { b64urlEncode } from "./hpke";
import { inboxThreads, projectInboxEvent } from "./projection";
import type { InboxEvent } from "./store";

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

/** One turn as the hub uploads it when it is over the cloud's per-event cap. */
function partsOf(turn: unknown, overrides: Partial<InboxEvent> = {}): InboxEvent[] {
  const bytes = new TextEncoder().encode(JSON.stringify(turn));
  const size = 32 * 1024, count = Math.ceil(bytes.length / size);
  return Array.from({ length: count }, (_, part) => event(
    { type: "cas.operator.turn.part", v: 1, event_id: "long", part, parts: count, data: b64urlEncode(bytes.slice(part * size, (part + 1) * size)) },
    overrides,
  ));
}

describe("inbox projection", () => {
  it("replays terminal questions followed by mirrored answers once in cloud feed order (cas-5c89)", () => {
    const question = event(hubTurn({ prompt_id: 811, source: "terminal", target: "terminal-history", prompt: "What changed?", operator: null }));
    const answer = event(hubTurn({
      prompt_id: 812, source: "supervisor", target: "operator", kind: "answer", recipient_device_id: "*",
      prompt: JSON.stringify({ schema_version: 2, reply_to: 811, answered_ids: [809, 810], message: "**Two fixes landed.**", summary: "Two fixes", device_id: "*", kind: "answer", attachments: [] }),
    }));
    const turns = inboxThreads([answer, question, answer, question], "hub-1")[0]?.turns;
    expect(turns).toMatchObject([
      { kind: "message", notificationId: 811, text: "What changed?", deviceId: "terminal", operatorLabel: "Terminal" },
      { kind: "reply", notificationId: 812, message: "**Two fixes landed.**", summary: "Two fixes", replyTo: 811, deviceId: "*", turnKind: "answer" },
    ]);
    expect(turns?.[1]).toMatchObject({ answeredIds: [809, 810] });
  });

  it("joins an oversized reply's parts into one intact turn beside later replies, and waits for a missing part", () => {
    const message = "é界🙂\"\n".repeat(7_000) + "end";
    const turn = hubTurn({ prompt_id: 900, source: "supervisor", target: "operator", prompt: JSON.stringify({ schema_version: 2, reply_to: null, message, summary: "", device_id: "*", kind: "answer", attachments: [] }) });
    const parts = partsOf(turn);
    const later = event(hubTurn({ prompt_id: 901, source: "supervisor", target: "operator", prompt: "Later." }));
    const replies = (events: InboxEvent[]) => (inboxThreads(events, "hub-1")[0]?.turns ?? []).map(reply => reply.kind === "reply" && reply.message);
    expect(replies([later, ...parts.toReversed(), parts[0]!])).toEqual([message, "Later."]);
    expect(replies([later, ...parts.slice(1)])).toEqual(["Later."]);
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

  it("groups one machine's turns by project and session in feed order and drops duplicates", () => {
    const long = "another project's 9 ".repeat(4_000);
    const reply = { ...hubTurn({ prompt_id: 9, target: "operator", prompt: "r", factory_session: "a" }), checkout_id: "first" };
    const other = { ...reply, checkout_id: "second", event_id: "other", snapshot: { ...reply.snapshot, prompt: "other checkout" } };
    const events = [
      event(hubTurn({ prompt_id: 7, target: "operator", prompt: "first", factory_session: "a" })),
      event(hubTurn({ prompt_id: 8, target: "operator", prompt: "other", factory_session: "b" }), { sessionId: "s_b" }),
      event(reply),
      event(reply),
      event(other),
      event({ ...reply, event_id: "distinct" }),
      event(hubTurn({ prompt_id: 10, target: "operator", prompt: "elsewhere", factory_session: "a" }), { hubId: "hub-2" }),
      ...partsOf(hubTurn({ prompt_id: 9, target: "operator", prompt: long, factory_session: "a" }), { projectId: "p2" }),
      event(hubTurn({ prompt_id: 12, source: "terminal", target: "terminal-history", prompt: "asked", factory_session: "a" })),
      event(hubTurn({ prompt_id: 12, source: "terminal", target: "terminal-history", prompt: "asked elsewhere", factory_session: "a" }), { projectId: "p2" }),
    ];
    const threads = inboxThreads(events, "hub-1");
    expect(threads.map(({ projectId, session, turns }) => [projectId, session, turns.map((turn) => (turn.kind === "command" ? 0 : turn.notificationId))])).toEqual([
      ["p1", "a", [7, 9, 9, 9, 12]],
      ["p1", "b", [8]],
      ["p2", "a", [9, 12]],
    ]);
    expect(threads[0]!.turns[2]).toMatchObject({ checkoutId: other.checkout_id, message: other.snapshot.prompt });
    expect(threads[0]!.turns[3]?.eventId).toBe("distinct");
    expect(threads[2]!.turns[0]).toMatchObject({ projectId: "p2", message: long });
  });
});
