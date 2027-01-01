import { replyText } from "../conversation-history";
import { b64urlDecode } from "./hpke";
import type { InboxEvent } from "./store";

export interface InboxMessage {
  kind: "message";
  hubId: string;
  projectId: string;
  sessionId: string;
  checkoutId?: string;
  session: string;
  notificationId: number;
  text: string;
  at: string;
  deviceId: string;
  operatorLabel?: string;
  replyTo?: number;
  eventId: string;
  sequence: string;
}

export interface InboxReply {
  kind: "reply";
  hubId: string;
  projectId: string;
  sessionId: string;
  checkoutId?: string;
  session: string;
  notificationId: number;
  message: string;
  summary: string;
  at: string;
  deviceId: string;
  replyTo: number | null;
  answeredIds?: number[];
  turnKind?: string;
  attachments: unknown[];
  eventId: string;
  sequence: string;
}

export interface InboxQueuedCommand {
  kind: "command";
  hubId: string;
  projectId: string;
  sessionId: string;
  session: string;
  commandId: string;
  text: string;
  at: string;
  deviceId: string;
  eventId: string;
  sequence: string;
}

export type InboxTurn = InboxMessage | InboxReply | InboxQueuedCommand;

const TURN_KINDS = new Set(["answer", "status", "receipt", "ask", "blocker"]);

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

function text(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function positiveInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : undefined;
}

function replyPayload(prompt: unknown): Record<string, unknown> | null {
  if (typeof prompt !== "string") return null;
  try {
    const payload = asRecord(JSON.parse(prompt));
    return payload && (payload.schema_version === 1 || payload.schema_version === 2) && typeof payload.message === "string" ? payload : null;
  } catch {
    return null;
  }
}

export function projectInboxEvent(event: InboxEvent): InboxTurn | null {
  if (event.verification !== "verified" || event.scope !== "session") return null;
  const plain = asRecord(event.plaintext);
  if (!plain || plain.type !== "cas.operator.turn" || plain.v !== 1) return null;
  const snapshot = asRecord(plain.snapshot);
  if (!snapshot) return null;
  const session = text(snapshot.factory_session) ?? text(plain.session_name);
  const at = text(snapshot.created_at) ?? event.storedAt;
  if (!session) return null;
  if (!event.projectId || !event.sessionId) return null;
  const base = { hubId: event.hubId, projectId: event.projectId, sessionId: event.sessionId, checkoutId: text(plain.checkout_id), session, at, eventId: text(plain.event_id) ?? event.eventId, sequence: event.sequence };

  const commandId = text(snapshot.command_id);
  const promptId = positiveInt(snapshot.prompt_id);
  if (commandId && promptId === undefined) {
    const source = text(snapshot.source) ?? "";
    return { kind: "command", ...base, commandId, text: text(snapshot.prompt) ?? "", deviceId: source.replace(/^commander:/, "") };
  }
  if (promptId === undefined) return null;

  const target = (text(snapshot.target) ?? "").trim().toLowerCase();
  const operator = asRecord(snapshot.operator);
  if (target === "operator") {
    const payload = replyPayload(snapshot.prompt);
    const kind = text(payload?.kind) ?? text(snapshot.kind) ?? (payload ? "answer" : undefined);
    const attachments = payload?.attachments ?? snapshot.attachments;
    return {
      kind: "reply",
      ...base,
      notificationId: promptId,
      message: replyText(text(payload?.message) ?? text(snapshot.prompt) ?? ""),
      summary: text(payload?.summary) ?? text(snapshot.summary) ?? "",
      deviceId: text(payload?.device_id) ?? text(snapshot.recipient_device_id) ?? "",
      replyTo: positiveInt(payload?.reply_to) ?? positiveInt(snapshot.acknowledge_prompt_id) ?? null,
      ...(Array.isArray(payload?.answered_ids) ? { answeredIds: payload.answered_ids.filter(id => positiveInt(id) !== undefined) } : {}),
      turnKind: kind && TURN_KINDS.has(kind) ? kind : undefined,
      attachments: Array.isArray(attachments) ? attachments : [],
    };
  }
  const terminal = snapshot.source === "terminal" && target === "terminal-history";
  if (operator || terminal) {
    return {
      kind: "message",
      ...base,
      notificationId: promptId,
      text: text(snapshot.prompt) ?? "",
      deviceId: terminal ? "terminal" : text(operator?.device_id) ?? "",
      operatorLabel: terminal ? "Terminal" : text(operator?.operator),
    };
  }
  return null;
}

// The hub splits a turn over the cloud's per-event cap into parts; it reads as one turn once every part is here.
function joinParts(events: readonly InboxEvent[]): InboxEvent[] {
  const turns = new Map<string, { first: InboxEvent; count: number; data: Map<number, string> }>();
  const whole: InboxEvent[] = [];
  for (const event of events) {
    const plain = event.verification === "verified" && event.scope === "session" ? asRecord(event.plaintext) : null;
    if (plain?.type !== "cas.operator.turn.part" || plain.v !== 1) { whole.push(event); continue; }
    const id = text(plain.event_id), data = text(plain.data), count = positiveInt(plain.parts), part = plain.part;
    if (!id || data === undefined || !count || typeof part !== "number") continue;
    const key = JSON.stringify([event.hubId, event.projectId, event.sessionId, id]);
    const turn = turns.get(key) ?? { first: event, count, data: new Map<number, string>() };
    if (part === 0) turn.first = event;
    turn.data.set(part, data);
    turns.set(key, turn);
  }
  for (const { first, count, data } of turns.values()) {
    const parts = Array.from({ length: Math.min(count, data.size) }, (_, part) => data.get(part));
    if (parts.length !== count || parts.includes(undefined)) continue;
    try {
      const bytes = parts.map(part => b64urlDecode(part!, "part"));
      const decoder = new TextDecoder("utf-8", { fatal: true });
      const json = bytes.map(part => decoder.decode(part, { stream: true })).join("") + decoder.decode();
      whole.push({ ...first, plaintext: JSON.parse(json) });
    } catch { continue; }
  }
  return whole;
}

/** One conversation on a hub. Its session name is a label: two projects can use the same one. */
export interface InboxThread {
  projectId: string;
  sessionId: string;
  session: string;
  turns: InboxTurn[];
}

export function inboxThreads(events: readonly InboxEvent[], hubId: string): InboxThread[] {
  const threads = new Map<string, InboxThread>();
  const seen = new Set<string>();
  const ordered = joinParts(events).sort((a, b) => (BigInt(a.sequence) < BigInt(b.sequence) ? -1 : 1));
  for (const event of ordered) {
    if (event.hubId !== hubId) continue;
    const turn = projectInboxEvent(event);
    if (!turn) continue;
    const key = JSON.stringify([turn.projectId, turn.sessionId]);
    // Separate checkouts share a routing scope, but allocate notification numbers independently.
    // For older turns only the original event ID distinguishes a replay from a second database.
    const identity = turn.kind === "command" ? JSON.stringify([key, turn.kind, turn.commandId])
      : JSON.stringify([key, turn.kind, turn.checkoutId ?? turn.eventId, turn.notificationId]);
    if (seen.has(identity)) continue;
    seen.add(identity);
    const thread = threads.get(key) ?? { projectId: turn.projectId, sessionId: turn.sessionId, session: turn.session, turns: [] };
    thread.turns.push(turn);
    threads.set(key, thread);
  }
  return [...threads.values()];
}
