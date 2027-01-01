import { b64urlDecode } from "./hpke";
import { replyText } from "../conversation-history";
import type { InboxEvent } from "./store";

export interface InboxMessage {
  kind: "message";
  hubId: string;
  projectId: string;
  databaseId?: string;
  sessionId: string;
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
  databaseId?: string;
  sessionId: string;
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
  databaseId?: string;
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

const TURN_KINDS = new Set(["answer", "status", "receipt", "ask", "blocker", "progress"]);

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
  const base = { databaseId: text(snapshot.database_id), hubId: event.hubId, projectId: event.projectId, sessionId: event.sessionId, session, at, eventId: event.eventId, sequence: event.sequence };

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

// The store commits verified transport rows and their cursor together. A
// partial turn stays invisible until every byte from the same route arrives.
export function completeEvents(events: readonly InboxEvent[], hub: string): InboxEvent[] {
  const complete: InboxEvent[] = [];
  const groups = new Map<string, Map<number, InboxEvent>>();
  for (const event of events) {
    if (event.hubId !== hub || event.scope !== "session" || event.verification !== "verified") continue;
    const part = asRecord(event.plaintext);
    if (part?.type !== "cas.operator.part") { complete.push(event); continue; }
    const id = text(part.event_id), index = part.index, count = positiveInt(part.count);
    if (part.v !== 1 || !id || !count || typeof index !== "number" || !Number.isSafeInteger(index)
      || index < 0 || index >= count || event.eventId !== id + "_part_" + String(index).padStart(8, "0")) continue;
    const key = JSON.stringify([event.accountId, event.feedGeneration, event.projectId, event.sessionId, id, count]);
    const group = groups.get(key) ?? new Map<number, InboxEvent>();
    groups.set(key, group);
    group.set(index, event);
    if (group.size !== count) continue;
    try {
      const decoder = new TextDecoder("utf-8", { fatal: true });
      let body = "";
      for (let i = 0; i < count; i++) {
        const bytes = asRecord(group.get(i)?.plaintext)?.bytes;
        if (typeof bytes !== "string") throw new Error("Missing part");
        body += decoder.decode(b64urlDecode(bytes, "turn"), { stream: true });
      }
      const snapshot = JSON.parse(body + decoder.decode());
      if (snapshot.event_id === id) complete.push({ ...group.get(0)!, eventId: id, plaintext: { type: "cas.operator.turn", v: 1, snapshot } });
    } catch { /* Corrupt groups must never become partial messages. */ }
  }
  return complete;
}

export function inboxThreads(events: readonly InboxEvent[], hubId: string): Map<string, InboxTurn[]> {
  const threads = new Map<string, InboxTurn[]>();
  const seen = new Set<string>();
  const ordered = completeEvents(events, hubId).sort((a, b) => (BigInt(a.sequence) < BigInt(b.sequence) ? -1 : 1));
  for (const event of ordered) {
    const turn = projectInboxEvent(event);
    if (!turn) continue;
    const identity = turn.eventId;
    if (seen.has(identity)) continue;
    seen.add(identity);
    const list = threads.get(turn.session) ?? [];
    list.push(turn);
    threads.set(turn.session, list);
  }
  return threads;
}
