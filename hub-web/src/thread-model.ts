import type { ConversationEvent, ConversationSend } from "./conversation-history";
import { hasBlockMarkdown, hasReplyMedia } from "./markdown-renderer";
import type { PairingCard } from "./operator-pairing";
import type { OperatorReply, OperatorTurnKind } from "./types";
import type { WorkEvent } from "./work-events";

export type ThreadSide = "you" | "supervisor";

export interface ThreadTurn {
  key: string;
  side: ThreadSide;
  kind: OperatorTurnKind | "send";
  event: ConversationEvent;
  first: boolean;
  last: boolean;
}

export interface ThreadGroup {
  type: "group";
  key: string;
  side: ThreadSide;
  turns: ThreadTurn[];
  time: string | undefined;
  clockAhead?: boolean;
}

export interface ThreadCoalesce {
  type: "coalesce";
  key: string;
  count: number;
  latest: string;
  replies: OperatorReply[];
  time: string | undefined;
  clockAhead?: boolean;
  session?: string;
}

export interface ThreadDay { type: "day"; key: string; label: string }
export interface ThreadSession { type: "session"; key: string; label: string }
export interface ThreadHistoryEnd { type: "history-end"; key: string; label: string }
export interface ThreadWorking { type: "working"; key: string }
export interface ThreadPairing { type: "pairing"; key: string; card: PairingCard }
export interface ThreadWork { type: "work"; key: string; events: WorkEvent[]; changedFiles?: WorkEvent[] }

export function workTurnKey(event: WorkEvent): string {
  return JSON.stringify([event.session, event.agent ?? "", event.turn]);
}

export type ThreadItem = ThreadDay | ThreadSession | ThreadGroup | ThreadCoalesce | ThreadHistoryEnd | ThreadWorking | ThreadPairing | ThreadWork;

export interface ThreadModelOptions {
  groupSize?: number;
  working?: boolean;
  pairing?: PairingCard;
  now?: number;
  historyEnd?: boolean;
  session?: string;
  work?: readonly WorkEvent[];
}

export function eventKey(event: ConversationEvent): string {
  return event.kind === "send" ? `send:${event.value.id}` : `reply:${event.value.notification_id}`;
}

function eventAt(event: ConversationEvent): number | undefined { return event.shownAt ?? event.at; }

const clockFormat = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit", hour12: true });

export function clockLabel(at: number | undefined): string | undefined {
  if (at === undefined) return undefined;
  return clockFormat.format(new Date(at));
}

export function shownTimes(events: readonly ConversationEvent[], now: number): Array<{ at: number | undefined; clockAhead: boolean }> {
  const shown: Array<{ at: number | undefined; clockAhead: boolean }> = new Array(events.length);
  let floor = now;
  for (let index = events.length - 1; index >= 0; index -= 1) {
    const event = events[index]!;
    const stamp = eventAt(event);
    if (stamp === undefined) { shown[index] = { at: undefined, clockAhead: false }; continue; }
    const own = Math.min(stamp, event.arrivedAt ?? stamp);
    floor = Math.min(own, floor);
    if (event.kind === "send") { shown[index] = { at: own, clockAhead: false }; continue; }
    const measured = event.seenLive ? own : event.at ?? stamp;
    shown[index] = { at: floor, clockAhead: event.clockAhead === true || Math.floor(measured / 60_000) !== Math.floor(floor / 60_000) };
  }
  return shown;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function stampLabel(at: number | undefined, now: number): string | undefined {
  const clock = clockLabel(at);
  if (at === undefined || clock === undefined) return undefined;
  if (dayKey(at) === dayKey(now)) return clock;
  const date = new Date(at);
  const year = date.getFullYear() === new Date(now).getFullYear() ? "" : ` ${date.getFullYear()}`;
  return `${MONTHS[date.getMonth()]} ${date.getDate()}${year}, ${clock}`;
}

function dayKey(at: number): string {
  const date = new Date(at);
  return `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
}

const sameYearDay = new Intl.DateTimeFormat(undefined, { weekday: "short", day: "numeric", month: "short" });
const otherYearDay = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short", year: "numeric" });

export function dayLabel(at: number, now: number): string {
  const key = dayKey(at);
  if (key === dayKey(now)) return "Today";
  if (key === dayKey(now - 86_400_000)) return "Yesterday";
  const date = new Date(at);
  const sameYear = date.getFullYear() === new Date(now).getFullYear();
  return (sameYear ? sameYearDay : otherYearDay).format(date);
}

function turnOf(event: ConversationEvent): ThreadTurn {
  if (event.kind === "send") return { key: eventKey(event), side: "you", kind: "send", event, first: false, last: false };
  return { key: eventKey(event), side: "supervisor", kind: event.value.kind ?? "answer", event, first: false, last: false };
}

export const STATUS_FOLD_LIMIT = 140;

const STATUS_ASK = /\bwaiting on (?:you|your)\b|\b(?:need|needs|needed) (?:you|your)\b|\byour (?:call|decision|answer|approval|input|go-ahead|sign-off)\b|\bover to you\b|\?(?:\s|$)/i;

export function statusAsks(message: string): boolean {
  return STATUS_ASK.test(message);
}

export function foldsAsStatus(message: string): boolean {
  return message.trim().length <= STATUS_FOLD_LIMIT && !statusAsks(message) && !hasBlockMarkdown(message) && !hasReplyMedia(message)
    && !/\[[^\]\n]+\]\((?:reply|task|time):/i.test(message)
    && !messageBlocks(message).some(block => block.type === "table");
}

export const GROUP_SPLIT_MS = 5 * 60_000;

export function threadModel(events: readonly ConversationEvent[], options: ThreadModelOptions = {}): ThreadItem[] {
  const now = options.now ?? Date.now();
  const items: ThreadItem[] = [];
  let lastDay: string | undefined;
  let lastSession: string | undefined;
  let group: ThreadGroup | undefined;
  let coalesce: ThreadCoalesce | undefined;

  let groupLastAt: number | undefined;
  const closeGroup = (): void => {
    groupLastAt = undefined;
    if (!group) return;
    const first = group.turns[0], last = group.turns[group.turns.length - 1];
    if (first) first.first = true;
    if (last) last.last = true;
    group = undefined;
  };

  const work = options.work ?? [];
  let nextWork = 0;
  const flushWork = (until: number | undefined): void => {
    const start = nextWork;
    while (nextWork < work.length && (until === undefined || work[nextWork]!.at < until)) nextWork += 1;
    if (nextWork === start) return;
    closeGroup(); coalesce = undefined;
    const run = work.slice(start, nextWork);
    if (lastDay === undefined) {
      lastDay = dayKey(run[0]!.at);
      items.push({ type: "day", key: `day:${lastDay}`, label: dayLabel(run[0]!.at, now) });
    }
    items.push({ type: "work", key: `work:${run[0]!.id}`, events: run });
  };

  const times = shownTimes(events, now);
  events.forEach((event, index) => {
    const { at, clockAhead } = times[index]!;
    if (at !== undefined) {
      if (index === 0 && !options.historyEnd) while (nextWork < work.length && work[nextWork]!.at < at) nextWork += 1;
      else flushWork(at);
    }
    if (at !== undefined) {
      const day = dayKey(at);
      if (day !== lastDay) {
        closeGroup(); coalesce = undefined;
        lastDay = day;
        const dayKeyed = items.some((item) => item.key === `day:${day}`) ? `day:${day}:${items.length}` : `day:${day}`;
        items.push({ type: "day", key: dayKeyed, label: dayLabel(at, now) });
      }
    } else if (lastDay === undefined && items.length === 0) {
      lastDay = dayKey(now);
      items.push({ type: "day", key: `day:${lastDay}`, label: "Today" });
    }

    const session = event.session ?? options.session;
    if (session && index === 0 && session === options.session) lastSession = session;
    if (session && session !== lastSession) {
      closeGroup(); coalesce = undefined;
      lastSession = session;
      items.push({
        type: "session",
        key: `session:${session}:${eventKey(event)}`,
        label: `session ${session} started ${clockLabel(at) ?? "earlier"}`,
      });
    }

    if (event.kind === "reply" && event.value.kind === "status" && !event.value.attachments?.length && foldsAsStatus(event.value.message)) {
      closeGroup();
      if (!coalesce) {
        coalesce = { type: "coalesce", key: `coalesce:${event.value.notification_id}`, count: 0, latest: "", replies: [], time: undefined, ...(event.session ? { session: event.session } : {}) };
        items.push(coalesce);
      }
      coalesce.count += 1;
      coalesce.latest = event.value.message;
      coalesce.replies.push(event.value);
      coalesce.time = stampLabel(at, now) ?? coalesce.time;
      if (at !== undefined) coalesce.clockAhead = clockAhead;
      return;
    }
    coalesce = undefined;

    const turn = turnOf(event);
    const apart = group !== undefined && at !== undefined && groupLastAt !== undefined && at - groupLastAt >= GROUP_SPLIT_MS;
    const mixed = group !== undefined && (group.turns[0]!.kind === "progress") !== (turn.kind === "progress");
    if (!group || group.side !== turn.side || apart || mixed || group.turns.length >= (options.groupSize ?? Infinity)) {
      closeGroup();
      group = { type: "group", key: `group:${turn.key}`, side: turn.side, turns: [], time: undefined };
      items.push(group);
    }
    group.turns.push(turn);
    group.time = stampLabel(at, now) ?? group.time;
    if (at !== undefined) { group.clockAhead = clockAhead; groupLastAt = at; }
  });
  if (events.length > 0) flushWork(undefined);
  closeGroup();
  const changes = new Map<string, { snapshot?: WorkEvent; owner: ThreadWork }>();
  for (const item of items) {
    if (item.type !== "work") continue;
    item.changedFiles = [];
    for (const event of item.events) {
      if (!event.turn) continue;
      const key = workTurnKey(event);
      const snapshot = event.changed_files ? event : changes.get(key)?.snapshot;
      changes.set(key, { snapshot, owner: item });
    }
  }
  for (const { snapshot, owner } of changes.values()) if (snapshot?.changed_files?.files.length) owner.changedFiles!.push(snapshot);
  if (events.length > 0) {
    if (options.historyEnd) items.unshift({ type: "history-end", key: "history-end", label: "No earlier history" });
    const newest = events.at(-1);
    const sending = newest?.kind === "send" && newest.value.state === "sending" && !newest.value.held;
    if (options.working && !sending) items.push({ type: "working", key: "working" });
  }
  if (options.pairing) items.push({ type: "pairing", key: "pairing", card: options.pairing });
  return items;
}

export function coalesceText(item: ThreadCoalesce): string {
  return item.count > 1 ? `${item.count - 1} more update${item.count === 2 ? "" : "s"} · ${item.latest}` : item.latest;
}

export function sendOf(turn: ThreadTurn): ConversationSend | undefined {
  return turn.event.kind === "send" ? turn.event.value : undefined;
}

export function replyOf(turn: ThreadTurn): OperatorReply | undefined {
  return turn.event.kind === "reply" ? turn.event.value : undefined;
}


export type ColumnAlign = "left" | "center" | "right";

export interface EvidenceTable {
  header: string[] | undefined;
  rows: string[][];
  align?: (ColumnAlign | undefined)[];
}

export type MessageBlock = { type: "text"; text: string } | { type: "table"; table: EvidenceTable; source: string };

function splitCells(line: string): string[] | undefined {
  const source = line.trim();
  if (!source.startsWith("|")) return undefined;
  const cells: string[] = [];
  let cell = "";
  let lastDelimiter = false;
  for (let index = 1; index < source.length; index += 1) {
    const char = source[index]!;
    if (char === "\\" && source[index + 1] === "\\") {
      cell += "\\\\"; index += 1; lastDelimiter = false;
    } else if (char === "\\" && source[index + 1] === "|") {
      cell += "|"; index += 1; lastDelimiter = false;
    } else if (char === "|") {
      cells.push(cell.trim()); cell = ""; lastDelimiter = true;
    } else { cell += char; lastDelimiter = false; }
  }
  return lastDelimiter ? cells : undefined;
}

export function tableCsv(rows: string[][]): string {
  return rows.map(row => row.map(value => {
    const cell = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value;
    return /[",\r\n]/.test(cell) ? `"${cell.replace(/"/g, '""')}"` : cell;
  }).join(",")).join("\r\n");
}

export function messageBlocks(message: string): MessageBlock[] {
  const blocks: MessageBlock[] = [];
  const parts = message.split(/(\r\n|\r|\n)/);
  const lines = parts.filter((_, index) => index % 2 === 0);
  let text: string[] = [];
  let fence: string | undefined;
  const appendTextLine = (index: number): void => { text.push(parts.slice(index * 2, index * 2 + 2).join("")); };
  const flushText = (): void => {
    const joined = fence ? text.join("").trimStart() : text.join("").trim();
    if (joined) blocks.push({ type: "text", text: joined });
    text = [];
  };
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index]!;
    const marker = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      appendTextLine(index);
      if (marker && marker[1]![0] === fence[0] && marker[1]!.length >= fence.length && !marker[2]!.trim()) fence = undefined;
      continue;
    }
    if (marker && !(marker[1]![0] === "`" && marker[2]!.includes("`"))) {
      fence = marker[1]!;
      appendTextLine(index);
      continue;
    }
    if (!splitCells(line)) { appendTextLine(index); continue; }
    const rows: string[][] = [];
    let header: string[] | undefined;
    let align: (ColumnAlign | undefined)[] | undefined;
    const start = index;
    while (index < lines.length) {
      const cells = splitCells(lines[index]!);
      if (!cells) break;
      if (cells.every(cell => /^:?-{2,}:?$/.test(cell))) {
        if (rows.length === 1 && header === undefined) {
          header = rows.pop();
          align = cells.map(cell => cell.endsWith(":") ? (cell.startsWith(":") ? "center" : "right") : cell.startsWith(":") ? "left" : undefined);
        }
      }
      else rows.push(cells);
      index += 1;
    }
    const source = parts.slice(start * 2, index * 2 - 1).join("");
    index -= 1;
    if (rows.length === 0 && header === undefined) continue;
    flushText();
    blocks.push({ type: "table", table: align?.some(Boolean) ? { header, rows, align } : { header, rows }, source });
  }
  flushText();
  return blocks;
}

export function cellTone(cell: string): "pass" | "flake" | "fail" | undefined {
  const value = cell.trim().toLowerCase();
  if (/[❌✗]/.test(value)) return "fail";
  const outcome = value.replace(/\b(?:0(?:\.0+)?|none|no|not|zero)\s+(?:fail(?:ed|ures?)?|errors?|red)\b/g, "");
  if (/\b(fail|failed|failures?|errors?|red)\b/.test(outcome)) return "fail";
  if (/\b(flake|flaky|warn|warning|skipped)\b/.test(value)) return "flake";
  if (/[✅✓]/.test(value) || /^(pass|passed|ok|green)$/.test(value) || /\b[1-9]\d*\s+(passed|green)\b/.test(value)) return "pass";
  return undefined;
}


const EVIDENCE_LINE = /^`?(?:[\w.@~-]+\/)*[\w.-]+\.\w+:\d+(?::\d+)?(?:\s*[·:—-]\s*.+)?`?$|^`[^`]+`$/;

export function blockerEvidence(message: string): { text: string; evidence: string | undefined } {
  const lines = message.trimEnd().split(/\r?\n/);
  const last = lines.at(-1)?.trim() ?? "";
  if (lines.length < 2 || !EVIDENCE_LINE.test(last)) return { text: message, evidence: undefined };
  return { text: lines.slice(0, -1).join("\n").trimEnd(), evidence: last.replace(/^`|`$/g, "") };
}
