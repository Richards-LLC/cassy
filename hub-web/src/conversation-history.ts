import { sentMessageLabel } from "./sent-attachments";
import type { ConversationHistoryMessage, ConversationHistoryReply, MessageQueued, OperatorReply } from "./types";
import type { PendingSend } from "./conversation-store";

export const RECEIPT_TIMEOUT_MS = 15_000;
export const RECEIPT_REPLY_GRACE_MS = 5_000;
export const CONFIRM_CUE_MS = 4_000;

function replyMatchesSend(reply: OperatorReply, id: number | undefined): boolean {
  return id !== undefined && (reply.reply_to === id || reply.answered_ids?.includes(id) === true);
}

export function replyText(message: string): string {
  return message.replace(/^(?:\[CAS reply:[^\r\n]*\]\r?\n)?<cas-message-quiet\/>(?:\r?\n|$)/, "");
}

function conversationReply(reply: OperatorReply): OperatorReply {
  return {
    ...reply,
    message: replyText(reply.message),
    reply_to: reply.reply_to ?? null,
    kind: reply.kind ?? "answer",
    attachments: reply.attachments ?? [],
  };
}

export interface ConversationSend {
  id: string;
  target: string;
  text: string;
  sessionStartedAt?: string;
  state: "sending" | "acknowledged" | "delivered" | "replied" | "error" | "unconfirmed";
  sentAt?: number;
  notificationId?: number;
  stamped?: boolean;
  deviceLabel?: string;
  error?: string;
  replyTo?: number;
  replaced?: boolean;
  unconfirmedAt?: number;
  dismissed?: boolean;
  held?: boolean;
  restored?: boolean;
  paneHold?: string;
}

export const RESTORED_MATCH_WINDOW_MS = 10 * 60_000;

export type AskRetirement = "dismissed" | "session-ended" | "handled";
export type ConversationEvent = { kind: "send"; value: ConversationSend; at?: number; shownAt?: number; arrivedAt?: number; clockAhead?: boolean; seenLive?: boolean; session?: string } | { kind: "reply"; value: OperatorReply; at?: number; shownAt?: number; arrivedAt?: number; clockAhead?: boolean; seenLive?: boolean; session?: string };

export function durableSeq(event: ConversationEvent): number | undefined {
  return event.kind === "send" ? event.value.notificationId : event.value.notification_id;
}

const CLOCK_AHEAD_MS = 60_000;

export function sessionCodename(session: string): string {
  return /([a-z]+-[a-z]+-\d+)$/i.exec(session)?.[1] ?? session;
}

export interface EarlierSession {
  session: string;
  events: ConversationEvent[];
  lastAt?: number;
}

export class ConversationHistory {
  private attentionSnapshot?: { through: number; open: Set<number> };
  setOpenAttention(replies: readonly ConversationHistoryReply[], through: number): void {
    for (const reply of replies) this.hydrateReply(reply);
    this.attentionSnapshot = { through, open: new Set(replies.map(reply => reply.notification_id)) };
  }
  readonly events: ConversationEvent[] = [];
  private readonly retained = new Map<string, { event: ConversationEvent; database?: string }>();

  retainEarlier(key: string, event: ConversationEvent, database?: string): void {
    // A conversation has one verified origin. A live row supersedes
    // its detached copy whichever transport supplied the number first.
    if (database) {
      const id = durableSeq(event)!;
      if (this.events.some(current => durableSeq(current) === id)) return;
      key = String(id);
    }
    this.retained.set(key, { event, database });
  }

  resetOrigin(): void {
    this.events.length = 0;
    this.machineAhead = false;
    this.skewMs = undefined;
    this.others.clear();
    this.retained.clear();
    this.keptTimes.clear();
    this.arrivals.clear();
    this.liveMarks.clear();
    this.liveArrivals.clear();
    this.dismissedAsks.clear();
    this.attentionSnapshot = undefined;
  }

  private readonly others = new Map<string, ConversationEvent[]>();
  currentSession?: string;
  private readonly dismissedAsks = new Set<number>();
  private machineAhead = false;
  private readonly arrivals = new Map<string, number>();
  private readonly liveArrivals = new Set<string>();
  private readonly liveMarks = new Map<string, boolean>();
  private skewMs?: number;

  seedArrivals(arrivals: { skew?: number; at: Record<string, number>; live?: Record<string, boolean> }): void {
    for (const [key, at] of Object.entries(arrivals.at)) if (!this.arrivals.has(key)) this.arrivals.set(key, at);
    for (const [key, marked] of Object.entries(arrivals.live ?? {})) if (!this.liveMarks.has(key)) this.liveMarks.set(key, marked);
    if (this.skewMs === undefined && arrivals.skew !== undefined) this.skewMs = arrivals.skew;
  }

  arrivalsRecord(limit = 400): { skew?: number; at: Record<string, number>; live?: Record<string, boolean> } {
    const at: Record<string, number> = {};
    for (const [key, value] of [...this.arrivals].sort(([, a], [, b]) => a - b).slice(-limit)) at[key] = value;
    const live: Record<string, boolean> = {};
    for (const [key, marked] of this.liveMarks) if (key in at) live[key] = marked;
    return { ...(this.skewMs === undefined ? {} : { skew: this.skewMs }), at, ...(Object.keys(live).length ? { live } : {}) };
  }

  machineLead(): number | undefined {
    return this.skewMs;
  }

  lastActivityAt(): number | undefined {
    let latest: number | undefined;
    for (const event of this.events) {
      if (event.kind === "send" && event.value.notificationId === undefined) continue;
      const at = event.shownAt ?? event.at;
      if (at === undefined || !Number.isFinite(at)) continue;
      const shown = Math.min(at, event.arrivedAt ?? at);
      if (latest === undefined || shown > latest) latest = shown;
    }
    return latest;
  }

  private arrivalFor(key: string, stamped: number | undefined, now: number): number {
    const seen = this.arrivals.get(key);
    if (seen !== undefined) {
      if (stamped !== undefined && (this.liveArrivals.has(key) || this.liveMarks.has(key))) this.skewMs = stamped - seen;
      return Math.min(seen, now);
    }
    const shown = stamped !== undefined && this.skewMs !== undefined ? Math.min(stamped - this.skewMs, now) : now;
    this.arrivals.set(key, Math.min(stamped ?? shown, shown));
    return shown;
  }
  private insert(event: ConversationEvent): void {
    const at = event.at ?? Number.POSITIVE_INFINITY;
    const index = this.events.findIndex((existing) => (existing.at ?? Number.POSITIVE_INFINITY) > at);
    if (index < 0) this.events.push(event);
    else this.events.splice(index, 0, event);
  }

  private insertDurable(event: ConversationEvent): void {
    const terminal = (item: ConversationEvent) => item.kind === "send" && item.value.target === "terminal-history";
    const inputs = this.events.filter(terminal);
    this.events.splice(0, this.events.length, ...this.events.filter(item => !terminal(item)));
    if (terminal(event)) inputs.push(event);
    else this.insertSequenced(event);
    inputs.sort((a, b) => (a.at ?? Number.POSITIVE_INFINITY) - (b.at ?? Number.POSITIVE_INFINITY));
    for (const input of inputs) this.insert(input);
  }

  private insertSequenced(event: ConversationEvent): void {
    const seq = durableSeq(event);
    if (seq === undefined) { this.insert(event); return; }
    const later = this.events.findIndex((existing) => { const other = durableSeq(existing); return other !== undefined && other > seq; });
    if (later >= 0) { this.events.splice(later, 0, event); return; }
    let start = 0;
    this.events.forEach((existing, index) => { const other = durableSeq(existing); if (other !== undefined && other < seq) start = index + 1; });
    const at = event.at ?? Number.POSITIVE_INFINITY;
    const index = this.events.findIndex((existing, position) => position >= start && (existing.at ?? Number.POSITIVE_INFINITY) > at);
    if (index < 0) this.events.push(event);
    else this.events.splice(index, 0, event);
  }

  private observeStamp(at: number | undefined, now: number): void {
    if (at !== undefined && at - now >= CLOCK_AHEAD_MS) this.machineAhead = true;
  }

  private static timestamp(value: string | undefined): number | undefined {
    if (!value) return undefined;
    const parsed = Date.parse(value);
    return Number.isFinite(parsed) ? parsed : undefined;
  }

  hasPending(): boolean {
    return this.events.some(event => event.kind === "send" && (event.value.state === "sending" || event.value.state === "acknowledged" || event.value.state === "delivered"));
  }

  awaitingReply(): boolean {
    return this.events.some(event => event.kind === "send" && !event.value.held && (event.value.state === "sending" || event.value.state === "acknowledged" || event.value.state === "delivered"));
  }
  submit(id: string, target: string, text: string, at: number = Date.now(), replyTo?: number, session?: string): void {
    const key = Math.max(at, this.latestAt());
    this.insert({ kind: "send", value: { id, target, text, state: "sending", sentAt: at, ...(replyTo === undefined ? {} : { replyTo }) }, at: key, ...(key === at ? {} : { shownAt: at }), session });
  }

  hold(id: string, target: string, text: string, at: number = Date.now(), replyTo?: number, session?: string, sessionStartedAt?: string): void {
    const key = Math.max(at, this.latestAt());
    this.insert({ kind: "send", value: { id, target, text, state: "sending", held: true, ...(replyTo === undefined ? {} : { replyTo }), ...(sessionStartedAt === undefined ? {} : { sessionStartedAt }) }, at: key, ...(key === at ? {} : { shownAt: at }), session });
  }

  rehold(id: string): ConversationSend | undefined {
    const send = this.events.find((event) => event.kind === "send" && event.value.id === id);
    if (!send || send.kind !== "send" || send.value.notificationId !== undefined || send.value.state !== "sending") return undefined;
    send.value.held = true;
    delete send.value.sentAt;
    return send.value;
  }

  release(id: string, at: number = Date.now()): boolean {
    const send = this.events.find((event) => event.kind === "send" && event.value.id === id);
    if (!send || send.kind !== "send" || !send.value.held) return false;
    delete send.value.held;
    send.value.sentAt = at;
    return true;
  }

  pendingSends(): PendingSend[] {
    return this.events.flatMap((event): PendingSend[] => {
      if (event.kind !== "send") return [];
      const send = event.value;
      if (send.notificationId !== undefined || send.dismissed || send.replaced) return [];
      const state = send.held ? "held" : send.state === "sending" || send.state === "unconfirmed" || send.state === "error" ? send.state : undefined;
      const at = event.shownAt ?? event.at;
      if (!state || at === undefined || !Number.isFinite(at)) return [];
      return [{
        id: send.id, target: send.target, text: send.text, state, at,
        ...(send.sessionStartedAt === undefined ? {} : { sessionStartedAt: send.sessionStartedAt }),
        ...(send.sentAt === undefined || send.held ? {} : { sentAt: send.sentAt }),
        ...(send.replyTo === undefined ? {} : { replyTo: send.replyTo }),
        ...(send.error === undefined ? {} : { error: send.error }),
        ...(event.session === undefined ? {} : { session: event.session }),
      }];
    });
  }

  markReplyPersisted(notificationId: number): void {
    for (const event of this.events) if (event.kind === "reply" && event.value.notification_id === notificationId) { event.value.device_persisted = true; delete event.value.device_store_failed; }
  }

  markReplyStoreFailed(notificationId: number): void {
    for (const event of this.events) if (event.kind === "reply" && event.value.notification_id === notificationId && !event.value.device_persisted) event.value.device_store_failed = true;
  }

  synchronizePending(sends: PendingSend[], now = Date.now(), receipts: Array<MessageQueued & { sentAt: number }> = []): PendingSend[] {
    for (const receipt of receipts) {
      const event = this.events.find(event => event.kind === "send" && event.value.id === receipt.client_ref);
      if (event?.kind === "send" && event.value.target === receipt.target) {
        event.value.sentAt ??= receipt.sentAt;
        this.acknowledge(receipt);
      }
    }
    const stored = new Map(sends.map((send) => [send.id, send]));
    const reheld: PendingSend[] = [];
    for (const event of [...this.events]) {
      if (event.kind !== "send" || event.value.notificationId !== undefined || event.value.dismissed || event.value.replaced) continue;
      const current = stored.get(event.value.id);
      if (!current) {
        this.events.splice(this.events.indexOf(event), 1);
      } else if (current.state === "held" && !event.value.held) {
        event.value.held = true;
        event.value.state = "sending";
        delete event.value.sentAt;
        delete event.value.unconfirmedAt;
        delete event.value.error;
        reheld.push(current);
      } else if (current.state !== "held") {
        delete event.value.held;
        event.value.state = current.state === "sending" && current.sentAt !== undefined && now < current.sentAt + RECEIPT_TIMEOUT_MS
          ? "sending" : current.state === "error" ? "error" : "unconfirmed";
        event.value.error = current.error;
        event.value.sentAt = current.sentAt;
        if (event.value.state === "unconfirmed") event.value.unconfirmedAt ??= now;
        else delete event.value.unconfirmedAt;
        event.value.restored = true;
      }
    }
    return [...reheld, ...this.restorePending(sends, now)];
  }

  restorePending(sends: PendingSend[], now: number = Date.now()): PendingSend[] {
    const held: PendingSend[] = [];
    for (const stored of sends) {
      if (this.events.some((event) => event.kind === "send" && event.value.id === stored.id)) continue;
      const value: ConversationSend = { id: stored.id, target: stored.target, text: stored.text, state: "sending", restored: true, ...(stored.replyTo === undefined ? {} : { replyTo: stored.replyTo }), ...(stored.sessionStartedAt === undefined ? {} : { sessionStartedAt: stored.sessionStartedAt }) };
      if (stored.state === "held") {
        value.held = true;
        held.push(stored);
      } else if (stored.state === "error") {
        value.state = "error";
        value.error = stored.error ?? "This message was not sent.";
      } else if (stored.state === "sending" && stored.sentAt !== undefined && now < stored.sentAt + RECEIPT_TIMEOUT_MS) {
        value.sentAt = stored.sentAt;
      } else {
        value.state = "unconfirmed";
        value.unconfirmedAt = now;
        if (stored.sentAt !== undefined) value.sentAt = stored.sentAt;
      }
      this.insert({ kind: "send", value, at: stored.at, ...(stored.session === undefined ? {} : { session: stored.session }) });
    }
    return held;
  }

  private latestAt(): number {
    return this.events.reduce((max, event) => (event.at !== undefined && Number.isFinite(event.at) && event.at > max ? event.at : max), Number.NEGATIVE_INFINITY);
  }

  private foreign(session: string | undefined): boolean {
    return session !== undefined && this.currentSession !== undefined && session !== this.currentSession;
  }

  private keepEarlier(event: ConversationEvent, session: string): void {
    let events = this.others.get(session);
    if (!events) this.others.set(session, (events = []));
    const seq = durableSeq(event);
    if (seq !== undefined && events.some((existing) => durableSeq(existing) === seq)) return;
    const later = seq === undefined ? -1 : events.findIndex((existing) => (durableSeq(existing) ?? Number.POSITIVE_INFINITY) > seq);
    if (later < 0) events.push(event); else events.splice(later, 0, event);
  }

  earlierSessions(): EarlierSession[] {
    const earlier = new Map(this.others);
    if (this.retained.size) {
      // An older tab can import a second copy without an origin. Hide only
      // matching copies while the verified turn is visible. Never give the
      // unverified record ownership of a live notification number.
      const verified = new Map<number, OperatorReply>();
      const ordered: ConversationEvent[] = [], unknown: ConversationEvent[] = [];
      for (const event of this.events) if (event.kind === "reply") verified.set(event.value.notification_id, event.value);
      for (const { event, database } of this.retained.values()) {
        if (!database) { unknown.push(event); continue; }
        ordered.push(event);
        if (event.kind === "reply") verified.set(event.value.notification_id, event.value);
      }
      // Only one verified database is admitted for this conversation.
      ordered.sort((a, b) => durableSeq(a)! - durableSeq(b)!);
      for (const event of unknown) {
        if (event.kind === "reply") {
          const reply = verified.get(event.value.notification_id);
          if (reply && replyText(reply.message) === replyText(event.value.message)
            && (reply.kind ?? "answer") === (event.value.kind ?? "answer")
            && reply.reply_to === event.value.reply_to && reply.device_id === event.value.device_id
            && JSON.stringify(reply.attachments ?? []) === JSON.stringify(event.value.attachments ?? [])) continue;
        }
        ordered.push(event);
      }
      if (ordered.length) earlier.set("", [...(earlier.get("") ?? []), ...ordered]);
    }
    return [...earlier].map(([session, events]) => {
      const stamps = events.flatMap((event) => event.at !== undefined && Number.isFinite(event.at) ? [event.at] : []);
      return { session, events: [...events], ...(stamps.length ? { lastAt: Math.max(...stamps) } : {}) };
    }).sort((a, b) => (b.lastAt ?? 0) - (a.lastAt ?? 0));
  }

  hydrateSend(message: ConversationHistoryMessage, now: number = Date.now()): void {
    const incoming = this.events.some((event) => event.kind === "reply" && replyMatchesSend(event.value, message.notification_id))
      ? "replied" : message.state === "sending" ? "acknowledged" : message.state;
    const paneHold = incoming === "acknowledged" ? message.pane_hold : undefined;
    if (this.foreign(message.session)) {
      this.keepEarlier({ kind: "send", value: { id: `history:${message.notification_id}`, target: message.target, text: message.text, state: incoming, notificationId: message.notification_id, stamped: message.stamped, deviceLabel: message.operator_label, ...(message.reply_to === undefined ? {} : { replyTo: message.reply_to }) }, at: ConversationHistory.timestamp(message.at), session: message.session }, message.session!);
      return;
    }
    this.retained.delete(String(message.notification_id));
    if (message.client_ref) this.acknowledge({ client_ref: message.client_ref, notification_id: message.notification_id, target: message.target, stamped: message.stamped, operator_label: message.operator_label });
    const existing = this.events.find((event) => event.kind === "send" && event.value.notificationId === message.notification_id);
    if (existing?.kind === "send") {
      existing.value.target = message.target;
      existing.value.text = message.text;
      if (incoming === "replied" || (existing.value.state !== "replied" && existing.value.state !== "delivered")) {
        existing.value.state = incoming;
      }
      if (paneHold && existing.value.state === "acknowledged") existing.value.paneHold = paneHold;
      else delete existing.value.paneHold;
      existing.value.stamped = message.stamped;
      existing.value.deviceLabel = message.operator_label;
      existing.value.replyTo = message.reply_to ?? existing.value.replyTo;
      delete existing.value.unconfirmedAt;
      delete existing.value.restored;
      existing.session ??= message.session;
      return;
    }
    const at = ConversationHistory.timestamp(message.at);
    const restored = message.client_ref ? undefined : this.events.find((event) => event.kind === "send" && event.value.restored && (event.value.state === "sending" || event.value.state === "unconfirmed") && event.value.notificationId === undefined
      && event.value.sentAt !== undefined && event.value.target === message.target && event.value.text === message.text
      && (at === undefined || at >= event.value.sentAt - RESTORED_MATCH_WINDOW_MS));
    if (restored?.kind === "send") {
      const value = restored.value;
      value.notificationId = message.notification_id;
      value.state = incoming;
      value.stamped = message.stamped;
      value.deviceLabel = message.operator_label;
      value.replyTo = message.reply_to ?? value.replyTo;
      if (paneHold) value.paneHold = paneHold;
      delete value.sentAt;
      delete value.unconfirmedAt;
      delete value.restored;
      restored.session ??= message.session;
      return;
    }
    this.observeStamp(at, now);
    const shownAt = this.arrivals.get(`s:${message.notification_id}`);
    this.insertDurable({
      kind: "send",
      value: {
        id: `history:${message.notification_id}`,
        target: message.target,
        text: message.text,
        state: incoming,
        notificationId: message.notification_id,
        stamped: message.stamped,
        deviceLabel: message.operator_label,
        ...(message.reply_to === undefined ? {} : { replyTo: message.reply_to }),
        ...(paneHold ? { paneHold } : {}),
      },
      at,
      ...(shownAt === undefined ? {} : { shownAt }),
      arrivedAt: this.arrivalFor(`s:${message.notification_id}`, at, now),
      session: message.session,
    });
  }
  answered(notificationId: number): ConversationSend | undefined {
    const direct = this.answeredDirectly(notificationId);
    if (direct) return direct;
    const request = this.events.find((event) => event.kind === "reply" && event.value.notification_id === notificationId);
    if (request?.kind !== "reply" || request.value.kind !== "secret") return undefined;
    for (const twin of this.events) {
      if (twin.kind !== "reply" || twin.value.kind !== "secret" || twin.value.notification_id === notificationId || twin.session !== request.session
        || twin.value.summary.trim() !== request.value.summary.trim() || twin.value.message.trim() !== request.value.message.trim()) continue;
      const answer = this.answeredDirectly(twin.value.notification_id);
      if (answer && (answer.notificationId ?? Infinity) > notificationId) return answer;
    }
    return undefined;
  }
  private answeredDirectly(notificationId: number): ConversationSend | undefined {
    for (const event of this.events) if (event.kind === "send" && event.value.replyTo === notificationId && event.value.state !== "error") return event.value;
    return undefined;
  }
  writtenSince(notificationId: number): boolean {
    const index = this.events.findIndex((event) => event.kind === "reply" && event.value.notification_id === notificationId);
    return index >= 0 && this.events.slice(index + 1).some((later) => later.kind === "send" && later.value.state !== "error" && later.value.state !== "unconfirmed");
  }
  waiting(): OperatorReply[] {
    const out: OperatorReply[] = [];
    this.events.forEach((event, index) => {
      if (event.kind !== "reply") return;
      const reply = event.value;
      if ((reply.kind === "ask" || reply.kind === "blocker" || reply.kind === "secret") && this.retirementAt(index)) return;
      if ((reply.kind === "ask" || reply.kind === "secret") && !this.answered(reply.notification_id)) out.push(reply);
      else if (reply.kind === "blocker" && !this.events.slice(index + 1).some((later) => later.kind === "send" && later.value.state !== "error" && later.value.state !== "unconfirmed")) out.push(reply);
    });
    return out;
  }
  pinnedAsk(): OperatorReply | undefined {
    return this.waiting().filter((reply) => reply.kind === "ask").at(-1);
  }
  retirement(notificationId: number): AskRetirement | undefined {
    const index = this.events.findIndex((event) => event.kind === "reply" && event.value.notification_id === notificationId);
    return index < 0 ? undefined : this.retirementAt(index);
  }
  private retirementAt(index: number): AskRetirement | undefined {
    const event = this.events[index];
    if (event?.kind !== "reply" || (event.value.kind !== "ask" && event.value.kind !== "blocker" && event.value.kind !== "secret")) return undefined;
    const reply = event.value;
    if ((reply.kind === "ask" || reply.kind === "secret") && this.answered(reply.notification_id)) return undefined;
    if (this.dismissedAsks.has(reply.notification_id)) return "dismissed";
    if (this.attentionSnapshot && reply.notification_id <= this.attentionSnapshot.through && !this.attentionSnapshot.open.has(reply.notification_id)) return "handled";
    const later = this.events.slice(index + 1);
    if (event.session && ((this.currentSession !== undefined && event.session !== this.currentSession) || later.some((next) => next.session !== undefined && next.session !== event.session))) return "session-ended";
    return undefined;
  }
  dismissAsk(notificationId: number): boolean {
    if (this.dismissedAsks.has(notificationId)) return false;
    this.dismissedAsks.add(notificationId);
    return true;
  }
  dismissedAskIds(): number[] { return [...this.dismissedAsks]; }
  dismissSend(id: string): boolean {
    const event = this.events.find((candidate) => candidate.kind === "send" && candidate.value.id === id);
    if (event?.kind !== "send" || event.value.dismissed || !this.isFailedSend(event.value)) return false;
    event.value.dismissed = true;
    return true;
  }
  dismissedSends(): ConversationSend[] {
    return this.events.flatMap((event) => event.kind === "send" && event.value.dismissed && this.isFailedSend(event.value) ? [event.value] : []);
  }
  restoreDismissed(): ConversationSend[] {
    const restored = this.dismissedSends();
    for (const send of restored) delete send.dismissed;
    return restored;
  }
  isFailedSend(send: ConversationSend): boolean {
    return (send.state === "error" && !send.replaced) || (send.state === "unconfirmed" && !this.repliedSince(send));
  }
  canRetrySend(send: ConversationSend): boolean {
    return send.notificationId === undefined && !send.replaced && (send.state === "error" || send.state === "unconfirmed");
  }
  visibleEvents(): ConversationEvent[] {
    return this.events.filter((event) => !(event.kind === "send" && event.value.dismissed && this.isFailedSend(event.value)));
  }
  acknowledge(receipt: MessageQueued): boolean {
    this.retained.delete(String(receipt.notification_id));
    const optimistic = this.events.find((event) => event.kind === "send" && event.value.id === receipt.client_ref && event.value.target === receipt.target);
    const durable = this.events.find((event) => event.kind === "send" && event.value.notificationId === receipt.notification_id && event.value.target === receipt.target);
    const send = optimistic ?? durable;
    if (!send || send.kind !== "send") return false;
    if (durable?.kind === "send" && durable !== send) {
      Object.assign(send.value, durable.value, { id: send.value.id });
      send.session ??= durable.session;
      delete send.value.unconfirmedAt;
      delete send.value.restored;
      this.events.splice(this.events.indexOf(durable), 1);
    }
    send.value.notificationId = receipt.notification_id;
    send.value.stamped = receipt.stamped;
    if (receipt.operator_label) send.value.deviceLabel = receipt.operator_label;
    else if (receipt.device_label && !send.value.deviceLabel) send.value.deviceLabel = receipt.device_label;
    const shown = send.shownAt ?? send.at;
    if (shown !== undefined && Number.isFinite(shown) && !this.arrivals.has(`s:${receipt.notification_id}`)) { this.arrivals.set(`s:${receipt.notification_id}`, shown); this.liveArrivals.add(`s:${receipt.notification_id}`); }
    delete send.value.dismissed;
    if (send.value.state === "replied" || this.events.some((event) => event.kind === "reply" && replyMatchesSend(event.value, receipt.notification_id))) send.value.state = "replied";
    else if (send.value.state !== "delivered") send.value.state = "acknowledged";
    if (send.value.held) send.value.sentAt ??= Date.now();
    delete send.value.held;
    delete send.value.error;
    return true;
  }
  reject(id: string, message: string): boolean {
    const send = this.events.find((event) => event.kind === "send" && event.value.id === id);
    if (!send || send.kind !== "send" || send.value.notificationId !== undefined) return false;
    send.value.state = "error";
    send.value.error = message;
    delete send.value.held;
    return true;
  }
  unconfirmSilent(now: number): string[] {
    const changed: string[] = [];
    this.events.forEach((event, index) => {
      const deadline = this.receiptDeadline(index);
      if (deadline === undefined || now < deadline || event.kind !== "send") return;
      event.value.state = "unconfirmed";
      event.value.unconfirmedAt = now;
      changed.push(event.value.id);
    });
    return changed;
  }
  unconfirmInFlight(now: number, ids?: ReadonlySet<string>): string[] {
    const changed: string[] = [];
    for (const event of this.events) {
      if (event.kind !== "send" || (ids && !ids.has(event.value.id)) || event.value.state !== "sending" || event.value.held || event.value.notificationId !== undefined || event.value.sentAt === undefined) continue;
      event.value.state = "unconfirmed";
      event.value.unconfirmedAt = now;
      changed.push(event.value.id);
    }
    return changed;
  }
  nextReceiptCheck(now: number): number | undefined {
    let next: number | undefined;
    this.events.forEach((_, index) => {
      const deadline = this.receiptDeadline(index);
      if (deadline !== undefined && (next === undefined || deadline < next)) next = deadline;
    });
    return next === undefined ? undefined : Math.max(0, next - now);
  }
  nextConfirmCue(now: number): number | undefined {
    let next: number | undefined;
    this.events.forEach((event, index) => {
      if (this.receiptDeadline(index) === undefined || event.kind !== "send" || event.value.sentAt === undefined) return;
      const cue = event.value.sentAt + CONFIRM_CUE_MS;
      if (cue > now && (next === undefined || cue < next)) next = cue;
    });
    return next === undefined ? undefined : next - now;
  }
  awaitsConfirmation(send: ConversationSend, now: number = Date.now()): boolean {
    if (send.state !== "sending" || send.held || send.notificationId !== undefined || send.sentAt === undefined) return false;
    const waited = now - send.sentAt;
    return waited >= CONFIRM_CUE_MS && waited < RECEIPT_TIMEOUT_MS;
  }
  private receiptDeadline(index: number): number | undefined {
    const event = this.events[index];
    if (event?.kind !== "send" || event.value.state !== "sending" || event.value.notificationId !== undefined || event.value.sentAt === undefined) return undefined;
    const sentAt = event.value.sentAt;
    const timeout = sentAt + RECEIPT_TIMEOUT_MS;
    if (event.value.restored) return timeout;
    const arrivals = this.events.slice(index + 1).flatMap((later) => later.kind === "reply" ? [later.arrivedAt ?? sentAt] : []);
    if (!arrivals.length) return timeout;
    return Math.min(timeout, Math.max(sentAt, Math.min(...arrivals)) + RECEIPT_REPLY_GRACE_MS);
  }
  discardRefused(id: string): boolean {
    const index = this.events.findIndex((event) => event.kind === "send" && event.value.id === id && (event.value.state === "error" || event.value.state === "unconfirmed"));
    if (index < 0) return false;
    this.events.splice(index, 1);
    return true;
  }
  retireRefused(id: string): boolean {
    const send = this.events.find((event) => event.kind === "send" && event.value.id === id && event.value.state === "error");
    if (!send || send.kind !== "send") return false;
    send.value.replaced = true;
    return true;
  }
  repliedSince(send: ConversationSend): boolean {
    const index = this.events.findIndex((event) => event.kind === "send" && event.value === send);
    if (index < 0) return false;
    const since = send.unconfirmedAt;
    return this.events.slice(index + 1).some((event) => event.kind === "reply" && event.value.kind !== "progress" && (since === undefined || (event.arrivedAt ?? event.at ?? 0) > since));
  }
  showsDeliveryStatus(send: ConversationSend): boolean {
    return send.state === "acknowledged" || send.state === "delivered";
  }
  preview(): string | undefined {
    for (let index = this.events.length - 1; index >= 0; index -= 1) {
      const event = this.events[index]!;
      if (event.kind === "reply") return event.value.message;
      if (event.value.dismissed && this.isFailedSend(event.value)) continue;
      if (event.value.state === "unconfirmed" && !this.repliedSince(event.value)) return `Not confirmed: ${sentMessageLabel(event.value.text)}`;
      if (event.value.state !== "error") return `You: ${sentMessageLabel(event.value.text)}`;
      if (!event.value.replaced) return `Not sent: ${sentMessageLabel(event.value.text)}`;
    }
    return undefined;
  }
  reply(reply: OperatorReply, at: number | undefined = Date.now(), session?: string, shownAt?: number, arrivedAt: number = Date.now(), placement: "time" | "durable" = "time", clockAhead = false, seenLive = false): void {
    if (this.events.some((event) => event.kind === "reply" && event.value.notification_id === reply.notification_id)) return;
    this.retained.delete(String(reply.notification_id));
    const normalized = conversationReply(reply);
    const event: ConversationEvent = { kind: "reply", value: normalized, at, ...(shownAt === undefined ? {} : { shownAt }), arrivedAt, ...(clockAhead ? { clockAhead } : {}), ...(seenLive ? { seenLive } : {}), session };
    if (placement === "durable") this.insertDurable(event);
    else this.insert(event);
    for (const event of this.events) {
      if (event.kind === "send" && replyMatchesSend(normalized, event.value.notificationId)) event.value.state = "replied";
    }
  }

  receive(reply: OperatorReply, at: number = Date.now(), session?: string): void {
    const id = `r:${reply.notification_id}`;
    if (!this.arrivals.has(id)) { this.arrivals.set(id, at); this.liveArrivals.add(id); }
    if (!this.liveMarks.has(id) && !this.events.some((event) => event.kind === "reply" && event.value.notification_id === reply.notification_id)) this.liveMarks.set(id, this.machineAhead);
    const key = Math.max(at, this.latestAt());
    this.reply(reply, key, session, key === at ? undefined : at, at, "durable", this.machineAhead, true);
  }

  hydrateKeptReply(reply: ConversationHistoryReply, now: number = Date.now()): void {
    const key = `r:${reply.notification_id}`;
    const shown = this.arrivals.get(key);
    if (!this.events.some((event) => event.kind === "reply" && event.value.notification_id === reply.notification_id)) this.keptTimes.add(reply.notification_id);
    this.hydrateReply(shown === undefined ? reply : { ...reply, at: new Date(shown).toISOString() }, now, true);
  }
  private readonly keptTimes = new Set<number>();

  hydrateReply(reply: ConversationHistoryReply, now: number = Date.now(), kept = false): void {
    const { at, ...live } = reply;
    const stamped = ConversationHistory.timestamp(at);
    if (!kept && stamped !== undefined && this.keptTimes.delete(reply.notification_id)) {
      const existing = this.events.find((event) => event.kind === "reply" && event.value.notification_id === reply.notification_id);
      if (existing) existing.at = stamped;
    }
    if (this.foreign(reply.session)) {
      this.keepEarlier({ kind: "reply", value: conversationReply(live), at: stamped, session: reply.session }, reply.session!);
      return;
    }
    if (!kept) this.observeStamp(stamped, now);
    const marked = this.liveMarks.get(`r:${reply.notification_id}`);
    const shownAt = this.arrivals.get(`r:${reply.notification_id}`);
    const arrival = kept && shownAt !== undefined ? Math.min(shownAt, now) : this.arrivalFor(`r:${reply.notification_id}`, stamped, now);
    this.reply(live, stamped, reply.session, shownAt, arrival, "durable", marked === true, marked !== undefined);
  }
}

export function supervisorWorking(
  history: Pick<ConversationHistory, "awaitingReply">,
  machine: { phase: string; authFailure?: unknown } | undefined,
  recentPaneOutput: boolean,
): boolean {
  return machine?.phase === "live" && !machine.authFailure
    && history.awaitingReply() && recentPaneOutput;
}

export interface HistoryCursor { hasEarlier: boolean; nextBefore?: number; loading: boolean; loaded: boolean }

export class HistoryPageState implements HistoryCursor {
  hasEarlier = false;
  nextBefore?: number;
  loading = false;
  loaded = false;
  requested = false;
  unavailable = false;
  private readonly requests = new Map<string, { before?: number; detail?: string }>();

  get failure(): { detail: string; before?: number } | undefined {
    let failure: { detail: string; before?: number } | undefined;
    for (const request of this.requests.values()) {
      if (request.detail !== undefined) failure = { detail: request.detail, before: request.before };
    }
    return failure;
  }

  request(requestId: string, before?: number): void {
    for (const [id, request] of this.requests) {
      if (request.before === before) this.requests.delete(id);
    }
    this.requests.set(requestId, { before });
    this.syncRequests();
  }

  fail(requestId: string, detail: string, before?: number): void {
    this.requests.set(requestId, { before, detail });
    this.syncRequests();
  }

  receive(page: { request_id: string; has_earlier: boolean; next_before?: number }): boolean {
    const older = this.requests.get(page.request_id)?.before !== undefined;
    this.requests.delete(page.request_id);
    applyHistoryCursor(this, page);
    this.syncRequests();
    return older;
  }

  private syncRequests(): void {
    const pending = [...this.requests.values()].filter(request => request.detail === undefined);
    this.loading = pending.some(request => request.before !== undefined);
    this.requested = pending.length > 0;
  }
}

export function applyHistoryCursor(cursor: HistoryCursor, page: { has_earlier: boolean; next_before?: number }): void {
  const first = !cursor.loaded;
  cursor.loaded = true;
  if (first) {
    cursor.loading = false;
    cursor.hasEarlier = page.has_earlier;
    cursor.nextBefore = page.next_before;
    return;
  }
  if (!page.has_earlier) {
    cursor.loading = false;
    cursor.hasEarlier = false;
    cursor.nextBefore = undefined;
    return;
  }
  if (!cursor.hasEarlier) return;
  const older = page.next_before !== undefined && (cursor.nextBefore === undefined || page.next_before < cursor.nextBefore);
  if (!older) return;
  cursor.loading = false;
  cursor.nextBefore = page.next_before;
}

export function waitingQuestion(history: ConversationHistory | undefined): string | undefined {
  const ask = history?.waiting()[0];
  if (!ask) return undefined;
  const summary = ask.summary?.trim();
  const machineCode = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$/;
  if (summary && !machineCode.test(summary)) return summary;
  const first = ask.message?.trim().split(/(?<=[.!?])\s+|\n/, 1)[0]?.trim();
  return first && !machineCode.test(first) ? first : undefined;
}
