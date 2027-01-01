import { replyText } from "../conversation-history";
import { b64urlDecode } from "./hpke";
import type { InboxEvent } from "./store";

export interface InboxMessage {
  kind: "message";
  hubId: string;
  databaseId?: string;
  projectId: string;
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
  databaseId?: string;
  projectId: string;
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
  databaseId?: string;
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

const TURN_KINDS = new Set(["answer", "status", "progress", "receipt", "ask", "blocker"]);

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

// Parts are individually authenticated. Project only a complete turn, at
// the position of its first part, even if delivery was interleaved.
function completeTurns(events: readonly InboxEvent[], hubId: string): InboxEvent[] {
  const turns: InboxEvent[] = [];
  const groups = new Map<string, { first: InboxEvent; chunks: Map<number, string> }>();
  for (const event of events) {
    if (event.hubId !== hubId || event.verification !== "verified" || event.scope !== "session") continue;
    const plain = asRecord(event.plaintext);
    if (plain?.type !== "cas.operator.turn" || plain.v !== 1) continue;
    const snapshot = asRecord(plain.snapshot);
    if (!snapshot?.turn_id) { turns.push(event); continue; }
    const { turn_id, part, parts, data } = snapshot;
    if (!text(turn_id) || !positiveInt(parts) || typeof part !== "number" || !Number.isSafeInteger(part)
        || part < 0 || part >= Number(parts) || typeof data !== "string") continue;
    const key = JSON.stringify([event.accountId, event.feedGeneration, event.projectId, event.sessionId, plain.session_name, turn_id, parts]);
    let group = groups.get(key);
    if (!group) { group = { first: event, chunks: new Map() }; groups.set(key, group); }
    group.chunks.set(part, data);
    if (group.chunks.size !== parts) continue;
    try {
      const decoder = new TextDecoder("utf-8", { fatal: true });
      let json = "";
      for (let i = 0; i < parts; i++) json += decoder.decode(b64urlDecode(group.chunks.get(i)!, "turn part"), { stream: true });
      turns.push({ ...group.first, plaintext: { ...plain, snapshot: JSON.parse(json + decoder.decode()) } });
      groups.delete(key);
    } catch { /* An invalid part cannot yield a partial message. */ }
  }
  return turns;
}

export function inboxThreads(events: readonly InboxEvent[], hubId: string): Map<string, InboxTurn[]> {
  const threads = new Map<string, InboxTurn[]>();
  const seen = new Set<string>();
  const bySequence = (a: InboxEvent, b: InboxEvent) => Number(BigInt(a.sequence) - BigInt(b.sequence));
  const ordered = completeTurns([...events].sort(bySequence), hubId).sort(bySequence);
  for (const event of ordered) {
    const turn = projectInboxEvent(event);
    if (!turn) continue;
    const thread = JSON.stringify([turn.projectId, turn.sessionId, turn.session, turn.databaseId]);
    const identity = JSON.stringify([thread, turn.kind, turn.kind === "command" ? turn.commandId : turn.notificationId]);
    if (seen.has(identity)) continue;
    seen.add(identity);
    const list = threads.get(thread) ?? [];
    list.push(turn);
    threads.set(thread, list);
  }
  return threads;
}
