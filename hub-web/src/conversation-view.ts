import { appendEmojiText } from "./emoji-text";
import { updateCommandReceipts, type CommandReceipt, type CommandKey } from "./supervisor-commands";
import { nativeCommandReceipt, sentAttachments, sentMessageLabel } from "./sent-attachments";
import { fitMachineLine, hostMarkup, sessionEndSummary } from "./conversation-shell";
import { joinSpoken, spokenSupervisor, supervisorDescription } from "./spoken-names";
import { machineMonogram } from "./machine-accent";
import { providerAvatarMarkup } from "./provider-mark";
import { appendInline, plainTextMarkdown, renderMarkdown } from "./markdown-renderer";
import { hydrateReplyFences, hydrateReplyFiles, hydrateReplyImages } from "./reply-images";
import { copyCollapsed, keepCollapsed } from "./media-window";
import { hydrateReplyLinks, parseReplyLink, replyLinksAnswer } from "./reply-links";
import type { ProgressTask } from "./progress-model";
import { syncReplyFold } from "./reply-fold";
import type { ArtifactViewResult } from "./artifact-open";
import { refusal } from "./refusal";
import { shouldFollowTail } from "./transcript";
import { placeBefore, reconcileChildren, ThreadWindow } from "./thread-window";
import { bindSwipeDismiss } from "./swipe-dismiss";
import { machineName } from "./conversation-list";
import { BROWSER_BLOCKED, BROWSER_UNSUPPORTED, CANT_REACH_RETRYING, NEEDS_PAIRING, UNSTEADY } from "./connection-state";
import { CONVERSATION_OPENING, OPENING_MOTION_DELAY_MS, openingLine } from "./connection-state-view";
import { sessionCodename, type ConversationEvent, type ConversationHistory, type ConversationSend, type EarlierSession } from "./conversation-history";
import type { ArtifactRef, OperatorReply, OperatorTurnKind, SessionEndOutcome } from "./types";
import type { WorkEvent } from "./work-events";
import type { PhaseLine } from "./live-phase";
import { renderWork, workSignature, type WorkRowsContext } from "./work-rows-view";
import type { PairingCard } from "./operator-pairing";
import { renderPairingCard, type PairingCardHandlers } from "./operator-pairing-view";
import { scrollRegion, type ScrollRegion } from "./scroll-region";
import {
  cellTone,
  coalesceText,
  dayLabel,
  stampLabel,
  messageBlocks,
  tableCsv,
  threadModel,
  type ThreadCoalesce,
  type ThreadGroup,
  type ThreadItem,
  type ThreadTurn,
} from "./thread-model";

function phaseSignature(phase?: PhaseLine): string {
  return JSON.stringify([phase?.label, phase?.state, phase?.step, phase?.active, phase?.unavailable, phase?.elapsed !== undefined, phase?.lastActivityAt !== undefined]);
}


type UnconfirmedRun = { count: number; last: boolean; expanded: boolean; key: string; members: string[] };

export interface TurnRenderContext {
  readonly document: Document;
  readonly turn: ThreadTurn;
  readonly reply: OperatorReply;
  readonly supervisor: string;
  readonly spokenSupervisor?: string;
  readonly body: () => HTMLElement[];
  readonly attachment?: ArtifactRef;
  readonly history?: ConversationHistory;
  readonly respond?: (reply: OperatorReply, text: string) => void | Promise<void>;
  readonly tasks?: readonly ProgressTask[];
  readonly openTask?: (id: string) => void;
  readonly replyLinkPending?: () => boolean;
  readonly answerSecret?: SecretAnswerer;
  readonly machine?: string;
  readonly pinned?: boolean;
}

export type RenderableKind = "ask" | "blocker" | "secret" | "attachment";
export type SecretAutoDelete = "keep" | "after_use" | "1h" | "24h";
export type SecretAnswerer = (request: OperatorReply, answer: { value: string; auto_delete?: SecretAutoDelete } | { decline: true }) => Promise<{ path?: string; auto_delete?: string | null }>;
export type TurnRenderer = (event: OperatorReply, context: TurnRenderContext) => HTMLElement;

const turnRenderers = new Map<RenderableKind, TurnRenderer>();

export type ReplyImageResolver = (reference: string, context: TurnRenderContext, page?: boolean) => Promise<ArtifactViewResult | undefined>;
let replyImageResolver: ReplyImageResolver | undefined;
export function registerReplyImageResolver(resolve: ReplyImageResolver): () => void {
  replyImageResolver = resolve;
  return () => { if (replyImageResolver === resolve) replyImageResolver = undefined; };
}

export function registerTurnRenderer(kind: RenderableKind, render: TurnRenderer): () => void {
  turnRenderers.set(kind, render);
  return () => { if (turnRenderers.get(kind) === render) turnRenderers.delete(kind); };
}

export interface ConversationViewOptions {
  sessionEnd?: () => SessionEndOutcome | undefined;
  supervisor: string;
  machine?: string;
  project?: string;
  harness?: () => string | undefined;
  working?: () => boolean;
  pairing?: () => PairingCard | undefined;
  pairingHandlers?: PairingCardHandlers;
  phase?: () => PhaseLine | undefined;
  header?: boolean;
  echo?: () => string | undefined;
  editMessage?: (text: string, send: ConversationSend) => void;
  retryMessage?: (send: ConversationSend) => void;
  cancelMessage?: (send: ConversationSend) => void;
  takeControl?: (send: ConversationSend) => void;
  controlHeld?: () => boolean;
  sessionLive?: () => boolean;
  commandReceipts?: () => readonly CommandReceipt[];
  commandStep?: (clientRef: string, key: CommandKey) => void;
  commandDismiss?: (clientRef: string) => void;
  controlHolder?: () => string | undefined;
  respond?: (ask: OperatorReply, text: string) => void | Promise<void>;
  tasks?: () => readonly ProgressTask[];
  openTask?: (id: string) => void;
  answerSecret?: SecretAnswerer;
  activity?: () => { at?: number; label?: string; terminal?: boolean } | undefined;
  connection?: () => string | undefined;
  loadEarlier?: (source?: "scroll") => void;
  hasEarlier?: () => boolean;
  loadingEarlier?: () => boolean;
  loadingHistory?: () => boolean;
  historyError?: () => { detail: string; before?: number } | undefined;
  retryHistory?: () => void;
  openingSince?: () => number | undefined;
  historyEnd?: () => boolean;
  dismissalsChanged?: () => void;
  work?: () => readonly WorkEvent[] | undefined;
  workRows?: WorkRowsContext;
}

const TICK = '<svg class="tick" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.6 8.6l3.3 3.3L13.4 4.4"/></svg>';
const CLOSE = '<svg class="close" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8"/></svg>';
const CHEVRON_UP = '<svg class="chevron" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 10l4-4 4 4"/></svg>';

export function askLine(message: string): string {
  const lines = message.split(/\r?\n/).map((line) => plainTextMarkdown(line)
    .replace(/^\s*(?:[-*•+]|\d+[.)])\s+/, "")
    .replace(/^\s*(?:ask|question|decision needed|decision)\s*:\s*/i, "")
    .trim()).filter(Boolean);
  const question = [...lines].reverse().find((line) => line.endsWith("?"));
  return question ?? lines[0] ?? "";
}

export function askLineElement(body: HTMLElement, message: string): HTMLElement | undefined {
  const question = askLine(message);
  if (!question) return undefined;
  const blocks = [...body.querySelectorAll<HTMLElement>("p, li, h1, h2, h3, h4, h5, h6, blockquote")];
  return blocks.reverse().find((block) => askLine(block.textContent ?? "") === question);
}

export function revealAskLine(body: HTMLElement, message: string): void {
  if (body.scrollHeight <= body.clientHeight) return;
  const line = askLineElement(body, message);
  if (!line) return;
  const style = body.ownerDocument.defaultView?.getComputedStyle(body);
  const padTop = parseFloat(style?.paddingTop ?? "") || 0;
  const padBottom = parseFloat(style?.paddingBottom ?? "") || 0;
  const box = body.getBoundingClientRect();
  const rect = line.getBoundingClientRect();
  const offset = rect.top - box.top - body.clientTop + body.scrollTop;
  body.scrollTop = Math.max(0, Math.min(offset - padTop, offset + rect.height + padBottom - body.clientHeight));
}

const WARN = '<svg class="warn" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 1.9 14.6 13.6H1.4Z"/><path d="M8 6.2v3.4"/><path d="M8 11.7v.1"/></svg>';

function landFocusIn(bubble: HTMLElement, className: string): void {
  const same = className ? [...bubble.querySelectorAll<HTMLElement>("button")].find((button) => button.className === className) : undefined;
  const target = same ?? bubble.querySelector<HTMLElement>(".conversation-retry") ?? bubble.querySelector<HTMLElement>("button");
  if (target) { target.focus({ preventScroll: true }); return; }
  bubble.tabIndex = -1;
  bubble.focus({ preventScroll: true });
}

function connectionKind(label: string | undefined): "live" | "degraded" | "pairing" | "blocked" | "unsupported" | "reconnecting" | "unreachable" {
  return label === undefined || label === "Live" ? "live"
    : label === BROWSER_BLOCKED ? "blocked"
      : label === BROWSER_UNSUPPORTED ? "unsupported"
    : label === "Degraded" || label === UNSTEADY ? "degraded"
      : label === NEEDS_PAIRING ? "pairing"
        : label === "Reconnecting" || label === "Connecting" || label === "Idle" || label === CANT_REACH_RETRYING ? "reconnecting"
          : "unreachable";
}

export function emptyThreadCopy(input: { project?: string; machine?: string; connection?: string; resolved: boolean }): { state: "loading" | "waiting" | "empty"; said: string } {
  const subject = input.project ? `the ${input.project} supervisor` : "this supervisor";
  const where = input.machine || "this machine";
  const subjectMachine = input.machine || "This machine";
  const label = input.connection;
  const kind = connectionKind(label);
  const none = `No messages from ${subject} in this session yet`;
  if (!input.resolved) {
    if (label === "Waiting for supervisor") return { state: "waiting", said: `${where} is connected. Waiting for ${subject} to take the queued message.` };
    if (kind === "live" || kind === "degraded" || label === "Connecting" || label === "Idle") return { state: "loading", said: "" };
    if (kind === "pairing") return { state: "waiting", said: `${subjectMachine} needs pairing again before messages from ${subject} can load.` };
    if (kind === "blocked") return { state: "waiting", said: `This browser is blocking its connection to ${where}. Allow Local network access for this site, and messages from ${subject} will load.` };
    if (kind === "unsupported") return { state: "waiting", said: `This browser can't connect to ${where}, so messages from ${subject} can't load. Update your browser, then reload this page.` };
    if (kind === "reconnecting") return { state: "waiting", said: `Reconnecting to ${where} — messages from ${subject} will load once it's back.` };
    return { state: "waiting", said: `${subjectMachine} can't be reached — messages from ${subject} will load once it's back.` };
  }
  if (label === "Waiting for supervisor") return { state: "empty", said: `${none}. ${where} is connected; waiting for the supervisor to take the queued message.` };
  if (kind === "live") return { state: "empty", said: `${none} — nothing is waiting on you.` };
  if (kind === "degraded") return { state: "empty", said: `${none}. The connection is unsteady, so a new one may arrive late.` };
  if (kind === "pairing") return { state: "empty", said: `${none}. ${subjectMachine} needs pairing again before new ones can arrive.` };
  if (kind === "blocked") return { state: "empty", said: `${none}. This browser is blocking its connection to ${where} — allow Local network access for this site to see anything new.` };
  if (kind === "unsupported") return { state: "empty", said: `${none}. This browser can't connect to ${where} — update your browser, then reload this page to see anything new.` };
  if (kind === "reconnecting") return { state: "empty", said: `${none}. Reconnecting to ${where} — anything new will show here once it's back.` };
  return { state: "empty", said: `${none}. ${subjectMachine} can't be reached — anything new will show here once it's back.` };
}

export function emptyCardActivityText(activity: { at?: number; terminal?: boolean }, now: number): string {
  if (activity.at === undefined) return "";
  return `${activity.terminal ? "Terminal output" : "Last active"} ${relativeAgo(activity.at, now)}`;
}

export function emptyActivityText(activity: { at?: number; label?: string }, now: number): string {
  const when = activity.at === undefined ? undefined : relativeAgo(activity.at, now);
  return ["Last activity", when, activity.label ? `· ${activity.label}` : undefined].filter(Boolean).join(" ");
}

function relativeAgo(at: number, now: number): string {
  const elapsed = Math.max(0, now - at);
  if (elapsed < 60_000) return "just now";
  if (elapsed < 3_600_000) return `${Math.floor(elapsed / 60_000)}m ago`;
  if (elapsed < 86_400_000) return `${Math.floor(elapsed / 3_600_000)}h ago`;
  return `${Math.floor(elapsed / 86_400_000)}d ago`;
}

export function earlierReplyQuote(document: Document, session: string, question?: string): HTMLElement {
  const quote = document.createElement("div");
  quote.className = "reply-quote"; quote.dataset.testid = "reply-quote";
  const firstLine = question ? plainTextMarkdown(question.split(/\r?\n/, 1)[0] ?? "").trim() : "";
  quote.textContent = firstLine
    ? `Reply to “${firstLine}” · ${sessionCodename(session)}`
    : `Reply to your message in earlier session ${sessionCodename(session)}`;
  quote.title = session;
  return quote;
}

export function earlierSessionLabel(entry: Pick<EarlierSession, "session" | "lastAt">, now: number): string {
  const when = entry.lastAt === undefined ? undefined : dayLabel(entry.lastAt, now);
  if (!entry.session) return `Earlier messages with no session recorded${when ? `, ${when}` : ""}`;
  return `Earlier session ${sessionCodename(entry.session)}${when ? `, ${when}` : ""}`;
}

function earlierSessionNode(document: Document, entry: EarlierSession, now: number, open: boolean): HTMLElement {
  const details = document.createElement("details"); details.className = "earlier-session";
  details.dataset.session = entry.session;
  details.open = open;
  const summary = document.createElement("summary");
  const label = document.createElement("span"); label.className = "earlier-label"; label.dataset.testid = "earlier-label"; label.textContent = earlierSessionLabel(entry, now);
  const count = document.createElement("span"); count.className = "earlier-count";
  count.textContent = `${entry.events.length} message${entry.events.length === 1 ? "" : "s"}`;
  summary.append(label, count);
  details.append(summary);
  const drawTurns = (): void => {
    if (!details.open) return;
    details.removeEventListener("toggle", drawTurns);
    const list = document.createElement("ol"); list.className = "earlier-turns";
    for (const event of entry.events) {
      const item = document.createElement("li"); item.className = `earlier-turn ${event.kind === "send" ? "you" : "supervisor"}`;
      const who = document.createElement("b"); who.textContent = event.kind === "send" ? (event.value.deviceLabel ? `You · ${event.value.deviceLabel}` : "You") : entry.session ? sessionCodename(entry.session) : "Supervisor";
      const time = document.createElement("time");
      if (event.at !== undefined && Number.isFinite(event.at)) {
        time.dateTime = new Date(event.at).toISOString();
        time.textContent = stampLabel(event.at, now) ?? "";
      }
      const text = document.createElement("p");
      text.textContent = plainTextMarkdown(event.kind === "send" ? sentMessageLabel(event.value.text) : event.value.message);
      item.append(who, " ", time, text);
      list.append(item);
    }
    details.append(list);
  };
  if (open) drawTurns();
  else details.addEventListener("toggle", drawTurns);
  return details;
}

export function unsentChipCopy(count: number, unconfirmed: number): { text: string; label: string } {
  if (unconfirmed === 0) {
    const noun = count === 1 ? "1 unsent message" : `${count} unsent messages`;
    return { text: noun, label: `Show ${noun}` };
  }
  const messages = count === 1 ? "message" : "messages";
  const status = unconfirmed === count ? "not confirmed" : "not sent or not confirmed";
  return { text: `${count} dismissed`, label: `Show ${count} dismissed ${messages}, ${status}` };
}

export class ConversationView {
  readonly element: HTMLElement;
  readonly pinned: HTMLElement;
  private readonly head: HTMLElement;
  private readonly loadEarlier: HTMLButtonElement;
  private readonly msgs: HTMLElement;
  private readonly endReceipt: HTMLElement;
  private readonly commands: HTMLElement;
  private commandSignature = "";
  private readonly empty: HTMLElement;
  private readonly earlier: HTMLElement;
  readonly jump: HTMLButtonElement;
  readonly unsent: HTMLButtonElement;
  private readonly options: ConversationViewOptions;
  private composing = false;
  private nodes = new Map<string, HTMLElement>();
  private readonly cachedNodes = new Map<string, HTMLElement>();
  private readonly window = new ThreadWindow();
  private readonly above: HTMLElement;
  private readonly below: HTMLElement;
  private readonly loadLater: HTMLButtonElement;
  private readonly historyFailure: HTMLElement;
  private readonly historyFailureDetail: HTMLElement;
  private windowFrame?: number;
  private windowUp = false;
  private model?: readonly ThreadItem[];
  private foldReplies = new Map<string, { key: string; eligible: boolean }>();
  private earlierIntent = false;
  private expanded = new Set<string>();
  private readonly reviewedRuns = new Set<string>();
  private readonly pendingReplyLinks = new Set<number>();
  private unconfirmedByKey = new Map<string, UnconfirmedRun>();
  private following = true;
  private place?: { key: string; offset: number };
  private placePending = false;
  private lastKnownScrollTop = 0;
  private loadEarlierFocus = false;
  private focusMoved?: HTMLElement;
  private focusedControl?: HTMLElement;
  private placingFocus = false;
  private pinPending = false;
  private pinDeferred = false;
  private lastViewportHeight?: number;
  private lastScrollHeight?: number;
  private disposed = false;
  private updateRequest?: object;
  private resize?: ResizeObserver;
  private readonly threadScroll: ScrollRegion;
  private contentChanges?: MutationObserver;
  private phase?: PhaseLine;
  private phaseClock?: ReturnType<typeof setInterval>;

  constructor(document: Document, private history: ConversationHistory, options: ConversationViewOptions | string, editMessage?: (text: string) => void) {
    this.options = typeof options === "string" ? { supervisor: options, editMessage } : options;
    const { supervisor } = this.options;
    this.element = document.createElement("div");
    this.element.className = "conversation-reading thread";
    this.element.dataset.testid = "conversation-thread";
    this.element.style.overflowAnchor = "none";
    this.threadScroll = scrollRegion(this.element, { role: "region", name: `Conversation with ${supervisor}` });
    this.element.addEventListener("conversation-reveal-turn", event => {
      const detail = (event as CustomEvent<{ history?: ConversationHistory; notificationId: number; turn?: HTMLElement }>).detail;
      const id = detail?.notificationId;
      if (detail?.history !== this.history || !Number.isSafeInteger(id)
        || !this.history.events.some(event => event.kind === "reply" && event.value.notification_id === id)) return;
      this.following = false;
      this.window.show(`reply:${id}`);
      this.update();
      detail.turn = this.msgs.querySelector<HTMLElement>(`[data-key="reply:${id}"]`) ?? undefined;
    });
    this.head = document.createElement("header"); this.head.className = "thead";
    const identity = document.createElement("div"); identity.className = "id";
    const name = document.createElement("b"); name.className = "codename"; name.textContent = supervisor;
    const where = document.createElement("span");
    where.textContent = [this.options.project, this.options.machine].filter(Boolean).join(" · ");
    identity.append(name, where);
    this.head.append(identity);
    this.loadEarlier = document.createElement("button");
    this.loadEarlier.type = "button";
    this.loadEarlier.className = "conversation-load-earlier";
    this.loadEarlier.textContent = "Load earlier";
    this.loadEarlier.hidden = true;
    this.loadEarlier.onclick = () => {
      this.following = false;
      this.focusMoved = undefined;
      this.loadEarlierFocus = this.element.ownerDocument.activeElement === this.loadEarlier;
      if (this.window.hasEarlier) { this.moveWindow(true); return; }
      this.options.loadEarlier?.();
    };
    this.commands = document.createElement("section");
    this.commands.className = "supervisor-command-receipts";
    this.commands.setAttribute("aria-label", "Supervisor command receipts");
    this.commands.setAttribute("aria-live", "polite");
    this.commands.hidden = true;
    this.endReceipt = document.createElement("section");
    this.endReceipt.className = "session-end-receipt";
    this.endReceipt.setAttribute("role", "status");
    this.endReceipt.hidden = true;
    this.msgs = document.createElement("div"); this.msgs.className = "msgs";
    this.msgs.setAttribute("role", "log");
    this.above = document.createElement("div"); this.below = document.createElement("div");
    for (const spacer of [this.above, this.below]) { spacer.setAttribute("aria-hidden", "true"); spacer.style.overflowAnchor = "none"; }
    this.loadLater = document.createElement("button"); this.loadLater.type = "button";
    this.loadLater.className = "conversation-load-earlier"; this.loadLater.textContent = "Load later"; this.loadLater.hidden = true;
    this.loadLater.onclick = () => this.moveWindow(false);
    this.historyFailure = document.createElement("div");
    this.historyFailure.className = "conversation-history-error";
    this.historyFailure.setAttribute("role", "alert");
    this.historyFailure.hidden = true;
    this.historyFailureDetail = document.createElement("p");
    const retryHistory = document.createElement("button"); retryHistory.type = "button";
    retryHistory.className = "conversation-load-earlier"; retryHistory.textContent = "Retry history";
    retryHistory.onclick = () => this.options.retryHistory?.();
    this.historyFailure.append(this.historyFailureDetail, retryHistory);
    this.empty = document.createElement("div"); this.empty.className = "empty"; this.empty.dataset.testid = "empty"; this.empty.hidden = true;
    this.jump = document.createElement("button"); this.jump.type = "button";
    this.jump.className = "conversation-jump"; this.jump.textContent = "Jump to latest"; this.jump.hidden = true;
    this.jump.onclick = () => { this.following = true; this.focusMoved = undefined; this.update(); this.pin(); };
    this.unsent = document.createElement("button"); this.unsent.type = "button";
    this.unsent.className = "conversation-unsent"; this.unsent.hidden = true;
    this.unsent.onclick = () => this.restoreUnsent();
    this.earlier = document.createElement("section"); this.earlier.className = "earlier-sessions"; this.earlier.hidden = true;
    this.earlier.setAttribute("aria-label", "Earlier sessions");
    this.element.append(...(this.options.header === false ? [] : [this.head]), this.earlier, this.loadEarlier, this.msgs, this.loadLater, this.empty, this.historyFailure, this.commands, this.endReceipt, this.jump);
    this.pinned = document.createElement("div"); this.pinned.className = "pinned-ask"; this.pinned.hidden = true;
    bindSwipeDismiss(this.pinned, { onDismiss: () => { const ask = this.history.pinnedAsk(); if (ask) this.dismissAsk(ask.notification_id, false); } });
    this.pinned.setAttribute("role", "region"); this.pinned.setAttribute("aria-label", `Waiting on you: question from ${supervisor}`);
    // Browser pinning/focus recovery also emits scroll. Only a reading gesture
    // may start an older network request; explicit Load earlier works as well.
    this.element.addEventListener("wheel", event => {
      this.noteEarlierIntent(event.deltaY < 0);
      if (this.earlierIntent && this.element.scrollTop <= Math.max(120, this.element.clientHeight / 2)) this.scrollWindow(true);
    }, { passive: true });
    this.element.addEventListener("keydown", event => {
      this.noteEarlierIntent(["ArrowUp", "PageUp", "Home"].includes(event.key) || (event.key === " " && event.shiftKey));
    });
    this.element.addEventListener("pointerdown", event => {
      const rect = this.element.getBoundingClientRect();
      if (event.target === this.element && event.clientX >= rect.left + this.element.clientLeft + this.element.clientWidth) this.noteEarlierIntent(true);
    });
    let touchY: number | undefined;
    this.element.addEventListener("touchstart", event => { touchY = event.touches[0]?.clientY; }, { passive: true });
    this.element.addEventListener("touchmove", event => {
      const next = event.touches[0]?.clientY;
      if (next !== undefined && touchY !== undefined) this.noteEarlierIntent(next > touchY);
      touchY = next;
    }, { passive: true });
    this.element.addEventListener("scroll", () => {
      // A preview can collapse (clamping scrollTop) and grow again before
      // the queued scroll arrives. With changed geometry, the upward offset
      // alone cannot identify a reader. Their input stops following before
      // layout or a pending pin can obscure it; ordinary scrolls at stable
      // geometry still claim the reading position (including scrollIntoView).
      this.pinDeferred = false;
      const scrollTop = this.element.scrollTop;
      const height = this.element.clientHeight;
      const contentHeight = this.element.scrollHeight;
      const layoutChanged = (this.lastViewportHeight !== undefined && height !== this.lastViewportHeight)
        || (this.lastScrollHeight !== undefined && contentHeight !== this.lastScrollHeight);
      const scrollingUp = scrollTop < this.lastKnownScrollTop;
      const readerLeftTail = scrollTop < this.lastKnownScrollTop - 1 && !shouldFollowTail(this.element)
        && (!this.following || !layoutChanged);
      if (readerLeftTail) {
        this.following = false;
        const anchorBottom = this.jump.hidden && scrollTop > 0 && this.lastKnownScrollTop - scrollTop < height;
        this.jump.hidden = false;
        if (anchorBottom) this.element.scrollTop = scrollTop + height - this.element.clientHeight;
        this.lastViewportHeight = this.element.clientHeight;
        this.lastScrollHeight = this.element.scrollHeight;
        this.lastKnownScrollTop = this.element.scrollTop;
        if (this.focusMoved && !this.shows(this.focusMoved)) this.focusMoved = undefined;
        this.notePlace();
        this.scrollWindow(true);
        return;
      }
      if (this.pinPending) return;
      // the phone keyboard shrinks the thread, and the browser's
      // own scroll adjustment for that lands here before the resize observer
      // does. A scroll that comes with a height change is layout, not the
      // reader scrolling away: a thread following its tail keeps following.
      if (this.lastViewportHeight !== undefined && height !== this.lastViewportHeight) {
        this.lastViewportHeight = height;
        if (this.following) { this.pin(); return; }
      }
      this.lastViewportHeight = height;
      const grew = this.lastScrollHeight !== undefined && contentHeight !== this.lastScrollHeight;
      this.lastScrollHeight = contentHeight;
      if (grew && this.following) { this.pin(); return; }
      this.following = !this.focusHeld() && shouldFollowTail(this.element);
      this.jump.hidden = this.following;
      this.lastKnownScrollTop = this.element.scrollTop;
      if (this.focusMoved && !this.shows(this.focusMoved)) this.focusMoved = undefined;
      this.notePlace();
      this.scrollWindow(scrollingUp);
    }, { passive: true });
    // Hide and Show keep the pressed button where it was: capture runs before the media folds, bubble after.
    let settle: (() => void) | undefined;
    this.element.addEventListener("click", event => {
      settle = event.target instanceof Element && event.target.closest(".media-window-toggle") ? this.holdPlace() : undefined;
    }, true);
    this.element.addEventListener("click", () => settle?.());
    this.element.addEventListener("focusin", (event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement) || target === this.element) return;
      if (target !== this.focusedControl && !this.placingFocus) {
        this.focusMoved = target;
        if (!this.shows(target) || (this.following && this.hiddenAtTail(target))) {
          this.following = false;
          this.jump.hidden = false;
          this.placePending = false;
          this.place = undefined;
        }
      }
      this.focusedControl = target;
    });
    this.element.addEventListener("focusout", (event) => {
      const next = event.relatedTarget;
      if (!(next instanceof Node) || this.element.contains(next)) return;
      this.focusedControl = undefined;
      this.focusMoved = undefined;
    });
    if (typeof ResizeObserver !== "undefined") {
      this.resize = new ResizeObserver(() => {
        for (const node of this.msgs.querySelectorAll<HTMLElement>(".coalesce-turn")) syncClampPill(node);
        this.syncReplyFolds();
        this.lastViewportHeight = this.element.clientHeight;
        this.fitEmptyMeta();
        this.noticeReset();
        this.restorePlace();
        if (this.following) this.pin();
      });
      this.resize.observe(this.element);
      this.resize.observe(this.msgs);
    }
    // Preview DOM changes can clamp and regrow the thread before either a
    // scroll event or ResizeObserver delivery. Re-pin in their microtask,
    // while explicit reading intent has already released following.
    this.contentChanges = new MutationObserver(() => {
      if (!this.disposed && this.following) this.pin();
    });
    this.contentChanges.observe(this.msgs, { childList: true, subtree: true, attributes: true, characterData: true });
  }

  requestUpdate(): void {
    if (this.disposed || this.updateRequest) return;
    const request = this.updateRequest = {};
    requestAnimationFrame(() => {
      if (!this.disposed && this.updateRequest === request) this.update();
    });
  }

  update(): void {
    const receipts = this.options.commandReceipts?.() ?? [];
    const signature = JSON.stringify(receipts);
    if (signature !== this.commandSignature) {
      this.commandSignature = signature;
      this.commands.hidden = !receipts.length;
      updateCommandReceipts(this.commands, receipts, (ref, key) => this.options.commandStep?.(ref, key), this.options.commandDismiss);
    }
    this.render(false);
  }

  private render(reuseModel: boolean): void {
    if (this.disposed) return;
    if (this.updateRequest) reuseModel = false;
    this.updateRequest = undefined;
    this.noticeReset();
    this.restorePlace();
    const anchor = this.following ? undefined : this.readingAnchor();
    this.window.measure(this.nodes);
    const offeredEarlier = !this.loadEarlier.hidden;
    let hasEarlier = this.options.hasEarlier?.() === true || this.window.hasEarlier;
    const loadingEarlier = this.options.loadingEarlier?.() === true;
    this.loadEarlier.hidden = !hasEarlier;
    this.renderLoadEarlier(loadingEarlier);
    const ended = this.options.sessionEnd?.();
    this.phase = ended ? undefined : this.options.phase?.();
    const working = !ended && (this.phase !== undefined || this.options.working?.() === true);
    if (!this.phase && this.phaseClock !== undefined) { clearInterval(this.phaseClock); this.phaseClock = undefined; }
    const work = this.options.work?.();
    if (!reuseModel || !this.model) {
      const events = this.history.visibleEvents();
      const replies = events.filter(event => event.kind === "reply");
      const newest = replies.filter(event => event.value.kind !== "progress").at(-1);
      this.foldReplies = new Map(replies.map(event => {
        const reply = event.value;
        const kind = reply.kind ?? "answer";
        const pending = /\]\(reply:/i.test(reply.message) && replyLinksAnswer(this.history.events, reply.notification_id) === undefined;
        return [`reply:${reply.notification_id}`, {
          key: `commander.reply-expanded:${JSON.stringify([reply.device_id, event.session ?? this.history.currentSession, reply.notification_id])}`,
          eligible: event !== newest && (kind === "answer" || kind === "status") && !pending && !/^\s*>\s*\[!(?:WARNING|CAUTION)\]/im.test(reply.message),
        }];
      }));
      const pairing = this.options.pairing?.();
      const modelOptions = { working, historyEnd: this.options.historyEnd?.() === true, session: this.history.currentSession, ...(work ? { work } : {}), ...(pairing ? { pairing } : {}) };
      this.unconfirmedByKey = new Map();
      if (events.some(event => event.kind === "send" && event.value.state === "unconfirmed")) {
        for (const item of threadModel(events, modelOptions)) {
          if (item.type !== "group" || item.side !== "you") continue;
          for (const [index, run] of this.deriveUnconfirmedRuns(item)) this.unconfirmedByKey.set(item.turns[index]!.key, run);
        }
      }
      this.model = threadModel(events, { ...modelOptions, groupSize: 4 });
    }
    const model = this.model;
    const firstPageLayout = this.resize !== undefined && this.following
      && this.nodes.size === 0 && (this.msgs.hidden || this.lastViewportHeight === undefined)
      && model.some(item => item.type === "group");
    const focused = documentActiveKey(this.msgs);
    const window = this.window.select(model, this.element.scrollTop, this.element.clientHeight, this.following, focused ?? anchor?.key);
    hasEarlier = this.options.hasEarlier?.() === true || this.window.hasEarlier;
    this.loadEarlier.hidden = !hasEarlier;
    this.loadLater.hidden = !this.window.hasLater;
    this.above.style.height = `${window.above}px`; this.below.style.height = `${window.below}px`;
    const document = this.element.ownerDocument;
    const next = new Map<string, HTMLElement>();
    const children: HTMLElement[] = [];
    for (const item of window.items) {
      let node = this.nodes.get(item.key) ?? this.cachedNodes.get(item.key);
      if (!node) node = document.createElement(item.type === "day" ? "p" : "div");
      this.renderItem(node, item);
      next.set(item.key, node);
      children.push(node);
      this.cachedNodes.delete(item.key);
      this.cachedNodes.set(item.key, node);
    }
    this.nodes = next;
    while (this.cachedNodes.size > 60) this.cachedNodes.delete(this.cachedNodes.keys().next().value!);
    const same = this.msgs.children.length === children.length && children.every((node, index) => this.msgs.children[index] === node);
    if (!same || window.above > 0 || window.below > 0) {
      const items = [...(window.above > 0 ? [this.above] : []), ...children, ...(window.below > 0 ? [this.below] : [])];
      if (this.msgs.childElementCount === 0) this.msgs.append(...items);
      else reconcileChildren(this.msgs, items);
    }
    this.renderPinned(document);
    this.renderUnsent();
    const historyError = this.options.historyError?.();
    const failureAnchor = historyError?.before === undefined ? this.empty : this.loadEarlier;
    const moveHistoryFailure = failureAnchor.nextElementSibling !== this.historyFailure;
    const revealHistoryFailure = !!historyError && (this.historyFailure.hidden || moveHistoryFailure);
    this.historyFailure.hidden = !historyError;
    this.historyFailureDetail.textContent = historyError?.detail ?? "";
    if (moveHistoryFailure) failureAnchor.after(this.historyFailure);
    this.renderEmpty(model.length === 0 && !historyError, this.options.loadingHistory?.() === true);
    this.renderEarlier(model.length === 0);
    this.endReceipt.hidden = !ended;
    if (ended) {
      this.empty.hidden = true;
      const title = document.createElement("strong"); title.textContent = "Session ended";
      const summary = document.createElement("p"); summary.textContent = sessionEndSummary(ended);
      const details = document.createElement("p"); details.className = "session-end-orphans";
      details.textContent = [ended.orphans.length ? `Still alive: ${ended.orphans.join(", ")}.` : "", ended.unverified?.length ? `Stop not verified: ${ended.unverified.join(", ")}.` : ""].filter(Boolean).join(" ");
      details.hidden = !details.textContent;
      this.endReceipt.replaceChildren(title, summary, details);
    }
    if (firstPageLayout && !revealHistoryFailure && !this.loadEarlierFocus) {
      this.contentChanges?.takeRecords();
      return;
    }
    this.syncReplyFolds();
    const held = anchor && this.anchorNode(anchor);
    if (anchor && held) {
      const drift = held.getBoundingClientRect().top - anchor.top;
      if (Math.abs(drift) > 0.5) this.element.scrollTop += drift;
      if (offeredEarlier && !hasEarlier) this.revealHistoryEnd();
    }
    this.restorePlace();
    if (!this.pinDeferred) this.lastKnownScrollTop = this.element.scrollTop;
    this.lastScrollHeight = this.element.scrollHeight;
    this.notePlace();
    if (this.following && document.getSelection()?.isCollapsed !== false) this.pinUnlessUnseen();
    if (this.loadEarlierFocus && !loadingEarlier) this.restoreLoadEarlierFocus(document);
    if (revealHistoryFailure) {
      if (historyError?.before !== undefined) {
        this.following = false;
        this.pinDeferred = false;
        this.placePending = false;
        this.place = undefined;
      }
      this.historyFailure.scrollIntoView?.({ block: "nearest" });
      this.lastKnownScrollTop = this.element.scrollTop;
      this.notePlace();
      this.jump.hidden = shouldFollowTail(this.element);
    }
  }

  private moveWindow(earlier: boolean): void {
    this.following = false;
    this.earlierIntent = false;
    this.place = undefined;
    this.placePending = false;
    this.lastKnownScrollTop = this.element.scrollTop;
    if (earlier) this.window.earlier(); else this.window.later();
    this.update();
    const first = [...this.msgs.children].find(node => node !== this.above && node !== this.below) as HTMLElement | undefined;
    if (first) this.element.scrollTop += first.getBoundingClientRect().top - this.element.getBoundingClientRect().top;
    this.lastKnownScrollTop = this.element.scrollTop;
    this.notePlace();
  }

  private noteEarlierIntent(up: boolean): void {
    this.earlierIntent = up;
    if (up && this.element.scrollTop > 0) this.following = false;
  }

  private scrollWindow(up: boolean): void {
    this.windowUp ||= up;
    if (this.windowFrame !== undefined) return;
    this.windowFrame = requestAnimationFrame(() => {
      this.windowFrame = undefined;
      const up = this.windowUp;
      this.windowUp = false;
      if (this.disposed) return;
      if (up && this.earlierIntent && this.element.scrollTop <= Math.max(120, this.element.clientHeight / 2)
        && !this.window.hasEarlier && this.options.hasEarlier?.() && !this.options.loadingEarlier?.()) {
        this.earlierIntent = false;
        this.options.loadEarlier?.("scroll");
      } else {
        const rows = [...this.nodes.values()];
        const first = rows[0]?.getBoundingClientRect();
        const last = rows.at(-1)?.getBoundingClientRect();
        const bounds = this.element.getBoundingClientRect();
        if ((this.window.hasEarlier && first && first.top >= bounds.top)
          || (this.window.hasLater && last && last.bottom <= bounds.bottom)) this.render(true);
      }
    });
  }

  private restoreLoadEarlierFocus(document: Document): void {
    const active = document.activeElement;
    const lost = !active || active === document.body || active === this.loadEarlier;
    if (!this.loadEarlier.hidden) {
      if (!lost) this.loadEarlierFocus = false;
      else if (active !== this.loadEarlier) this.placeFocus(this.loadEarlier);
      return;
    }
    this.loadEarlierFocus = false;
    if (!lost) return;
    const target = this.msgs.querySelector<HTMLElement>(":scope > .history-end") ?? this.msgs.querySelector<HTMLElement>("[data-key]");
    if (!target) { this.element.focus({ preventScroll: true }); return; }
    target.tabIndex = -1;
    this.placeFocus(target);
  }

  private placeFocus(target: HTMLElement): void {
    this.placingFocus = true;
    try { target.focus({ preventScroll: true }); } finally { this.placingFocus = false; }
  }

  private hiddenAtTail(element: HTMLElement): boolean {
    const view = this.element.getBoundingClientRect();
    const bottom = element.getBoundingClientRect().bottom - view.top + this.element.scrollTop;
    return bottom <= this.element.scrollHeight - this.element.clientHeight;
  }

  private shows(element: HTMLElement): boolean {
    const view = this.element.getBoundingClientRect();
    const box = element.getBoundingClientRect();
    return box.height > 0 && box.bottom > view.top && box.top < view.bottom;
  }

  private focusHeld(): HTMLElement | undefined {
    const target = this.focusMoved;
    const active = target?.ownerDocument.activeElement;
    if (target && target.isConnected && this.element.contains(target)
      && (active === target || !active || active === target.ownerDocument.body)) return target;
    this.focusMoved = undefined;
    return undefined;
  }

  private readingAnchor(): { key?: string; node: HTMLElement; top: number } | undefined {
    if (this.msgs.hidden) return undefined;
    const bounds = this.element.getBoundingClientRect();
    const visible = (node: HTMLElement) => { const box = node.getBoundingClientRect(); return box.height > 0 && box.bottom > bounds.top && box.top < bounds.bottom ? box.top : undefined; };
    for (const node of this.msgs.querySelectorAll<HTMLElement>("[data-key]")) {
      const at = visible(node);
      if (at !== undefined) return { key: node.dataset.key, node, top: at };
    }
    for (const child of this.msgs.children) {
      const at = visible(child as HTMLElement);
      if (at !== undefined) return { node: child as HTMLElement, top: at };
    }
    return undefined;
  }

  private revealHistoryEnd(): void {
    const end = this.msgs.querySelector<HTMLElement>(":scope > .history-end");
    if (!end) return;
    const view = this.element.getBoundingClientRect();
    const above = view.top - end.getBoundingClientRect().top;
    if (above <= 0) return;
    this.element.scrollTop -= above;
  }

  private notePlace(): void {
    if (this.following) { this.place = undefined; return; }
    if (!this.element.isConnected || this.element.clientHeight === 0 || this.placePending) return;
    const anchor = this.readingAnchor();
    if (anchor?.key === undefined) return;
    this.place = { key: anchor.key, offset: anchor.top - this.element.getBoundingClientRect().top };
  }

  private noticeReset(): void {
    if (!this.element.isConnected || this.element.clientHeight === 0) return;
    if (Math.abs(this.element.scrollTop - this.lastKnownScrollTop) > 1) {
      if (this.following || this.element.scrollTop <= 1) this.placePending = true;
      return;
    }
    if (!this.following && this.place) {
      const node = [...this.msgs.querySelectorAll<HTMLElement>("[data-key]")].find(item => item.dataset.key === this.place!.key);
      if (node) {
        const offset = node.getBoundingClientRect().top - this.element.getBoundingClientRect().top;
        if (Math.abs(offset - this.place.offset) > 1) this.placePending = true;
      }
    }
  }

  private restorePlace(): void {
    if (!this.placePending || !this.element.isConnected || this.element.clientHeight === 0) return;
    if (this.following) { this.placePending = false; this.pinUnlessUnseen(); return; }
    const place = this.place;
    if (!place) { this.placePending = false; return; }
    const node = [...this.msgs.querySelectorAll<HTMLElement>("[data-key]")].find((item) => item.dataset.key === place.key);
    if (!node) return;
    this.placePending = false;
    const focused = this.focusHeld();
    const before = this.element.scrollTop;
    const shownBefore = focused !== undefined && this.shows(focused);
    const offset = node.getBoundingClientRect().top - this.element.getBoundingClientRect().top;
    this.element.scrollTop += offset - place.offset;
    if (focused && shownBefore && !this.shows(focused)) {
      this.element.scrollTop = before;
      this.lastKnownScrollTop = before;
      this.notePlace();
    }
  }

  private anchorNode(anchor: { key?: string; node: HTMLElement }): HTMLElement | undefined {
    if (anchor.key !== undefined) {
      for (const node of this.msgs.querySelectorAll<HTMLElement>("[data-key]")) if (node.dataset.key === anchor.key) return node;
    }
    return anchor.node.isConnected ? anchor.node : undefined;
  }

  private renderLoadEarlier(loading: boolean): void {
    if (loading) this.element.setAttribute("aria-busy", "true");
    else this.element.removeAttribute("aria-busy");
    if (this.loadEarlier.disabled === loading && this.loadEarlier.dataset.loading === String(loading)) return;
    this.loadEarlier.disabled = loading;
    this.loadEarlier.dataset.loading = String(loading);
    const document = this.element.ownerDocument;
    if (!loading) { this.loadEarlier.textContent = "Load earlier"; return; }
    const dots = document.createElement("span"); dots.className = "dots"; dots.setAttribute("aria-hidden", "true");
    dots.append(document.createElement("i"), document.createElement("i"), document.createElement("i"));
    this.loadEarlier.replaceChildren(dots, document.createTextNode("Loading earlier…"));
  }

  private renderPinned(document: Document): void {
    const ask = this.history.pinnedAsk();
    if (!ask || !turnRenderers.has("ask")) {
      this.pinned.hidden = true; this.pinned.replaceChildren(); delete this.pinned.dataset.signature;
      return;
    }
    const signature = JSON.stringify([ask.notification_id, ask.message]);
    if (!this.pinned.hidden && this.pinned.dataset.signature === signature) return;
    const focused = document.activeElement instanceof HTMLElement && this.pinned.contains(document.activeElement)
      ? document.activeElement.className : undefined;
    this.pinned.dataset.signature = signature;
    this.pinned.dataset.collapsed = "true";
    const bar = document.createElement("div"); bar.className = "pinned-bar"; bar.dataset.testid = "pinned-bar";
    const jump = document.createElement("button"); jump.type = "button"; jump.className = "pinned-expand";
    const label = document.createElement("span"); label.className = "pinned-bar-label"; label.textContent = "Waiting on you:";
    const text = document.createElement("span"); text.className = "pinned-bar-text"; appendEmojiText(document, text, askLine(ask.message));
    const glyph = document.createElement("template"); glyph.innerHTML = CHEVRON_UP;
    jump.append(label, " ", text, glyph.content.firstElementChild!);
    jump.title = "Go to the question"; jump.setAttribute("aria-description", "Go to the question");
    jump.onclick = () => {
      this.following = false;
      this.window.show(`reply:${ask.notification_id}`);
      this.update();
      const turn = this.element.querySelector<HTMLElement>(`[data-key="reply:${ask.notification_id}"]`);
      if (turn) {
        turn.tabIndex = -1;
        turn.scrollIntoView?.({ block: "center" });
        turn.focus({ preventScroll: true });
      }
      if (!(ask.options ?? []).some(option => option.trim())) document.getElementById("message-text")?.focus({ preventScroll: true });
    };
    const dismiss = document.createElement("button"); dismiss.type = "button"; dismiss.className = "pinned-dismiss";
    dismiss.setAttribute("aria-label", "Dismiss question"); dismiss.title = "Dismiss question"; dismiss.innerHTML = CLOSE;
    dismiss.onclick = () => this.dismissAsk(ask.notification_id, true);
    bar.append(jump, dismiss); this.pinned.replaceChildren(bar); this.pinned.hidden = false;
    if (focused) [...this.pinned.querySelectorAll<HTMLElement>("button")].find(button => button.className === focused)?.focus({ preventScroll: true });
  }

  setComposing(composing: boolean): void {
    if (this.disposed || this.composing === composing) return;
    this.composing = composing;
    this.renderPinned(this.element.ownerDocument);
    if (this.following) this.pin();
  }

  private async answerSecret(request: OperatorReply, answer: Parameters<SecretAnswerer>[1]): ReturnType<SecretAnswerer> {
    const outcome = await this.options.answerSecret!(request, answer);
    setTimeout(() => {
      if (this.disposed || !this.history.dismissAsk(request.notification_id)) return;
      this.update();
      this.options.dismissalsChanged?.();
    }, 0);
    return outcome;
  }

  private dismissAsk(id: number, byKeyboard: boolean): void {
    if (!this.history.dismissAsk(id)) return;
    this.update();
    this.options.dismissalsChanged?.();
    if (byKeyboard) this.element.ownerDocument.querySelector<HTMLElement>("#message-text")?.focus({ preventScroll: true });
  }

  private dismissSend(send: ConversationSend, bubble: HTMLElement): void {
    const hadFocus = bubble.contains(this.element.ownerDocument.activeElement);
    if (!this.history.dismissSend(send.id)) return;
    this.update();
    this.options.dismissalsChanged?.();
    if (hadFocus && !this.unsent.hidden) this.unsent.focus({ preventScroll: true });
  }

  private restoreUnsent(): void {
    const restored = this.history.restoreDismissed();
    if (!restored.length) return;
    this.following = false;
    this.window.show(`send:${restored[0]!.id}`);
    this.update();
    this.options.dismissalsChanged?.();
    const key = `send:${restored[0]!.id}`;
    const first = [...this.msgs.querySelectorAll<HTMLElement>(".conversation-turn")].find((node) => node.dataset.key === key);
    if (!first) return;
    first.scrollIntoView?.({ block: "nearest" });
    landFocusIn(first, "conversation-retry");
  }

  private renderUnsent(): void {
    const dismissed = this.history.dismissedSends();
    const count = dismissed.length;
    this.unsent.hidden = count === 0;
    if (!count) { delete this.unsent.dataset.count; return; }
    const unconfirmed = dismissed.filter((send) => send.state === "unconfirmed").length;
    const signature = `${count}:${unconfirmed}`;
    if (this.unsent.dataset.count === signature) return;
    this.unsent.dataset.count = signature;
    this.unsent.dataset.tone = unconfirmed === count ? "caution" : "critical";
    const copy = unsentChipCopy(count, unconfirmed);
    const document = this.element.ownerDocument;
    const glyph = document.createElement("template"); glyph.innerHTML = WARN;
    const text = document.createElement("span"); text.textContent = copy.text;
    const action = document.createElement("span"); action.className = "conversation-unsent-show"; action.setAttribute("aria-hidden", "true"); action.textContent = "Show";
    this.unsent.replaceChildren(glyph.content.firstElementChild!, text, action);
    this.unsent.setAttribute("aria-label", copy.label);
  }

  private speakerOf(session: string | undefined): string {
    return session && this.history.currentSession !== undefined && session !== this.history.currentSession ? sessionCodename(session) : this.options.supervisor;
  }

  private spokenSpeakerOf(session: string | undefined): { name: string; description?: string } {
    const codename = this.speakerOf(session);
    const other = Boolean(session && this.history.currentSession !== undefined && session !== this.history.currentSession);
    const description = supervisorDescription(this.options.project, codename, other);
    return { name: spokenSupervisor(this.options.project, codename), ...(description ? { description } : {}) };
  }

  private respond(reply: OperatorReply, text: string): void | Promise<void> {
    if (!this.options.respond || this.pendingReplyLinks.has(reply.notification_id)) return;
    this.pendingReplyLinks.add(reply.notification_id);
    const finish = () => { this.pendingReplyLinks.delete(reply.notification_id); if (!this.disposed) this.update(); };
    let result: void | Promise<void>;
    try { result = this.options.respond(reply, text); }
    catch (error) { finish(); throw error; }
    if (result) return result.finally(finish);
    finish();
  }

  private replyLinkPending(notificationId: number): boolean {
    return this.pendingReplyLinks.has(notificationId) || this.history.events.some(event => event.kind === "send"
      && event.value.replyTo === notificationId && (event.value.state === "sending" || event.value.state === "unconfirmed"));
  }

  private context(document: Document, turn: ThreadTurn, reply: OperatorReply, pinned = false): TurnRenderContext {
    const context: TurnRenderContext = {
      document, turn, reply, supervisor: this.speakerOf(turn.event.session), ...(this.options.project ? { spokenSupervisor: this.spokenSpeakerOf(turn.event.session).name } : {}),
      body: () => renderBody(document, reply, context),
      history: this.history,
      respond: !this.options.respond || this.options.sessionEnd?.() || (turn.event.session !== undefined && this.history.currentSession !== undefined && turn.event.session !== this.history.currentSession) ? undefined : (reply, text) => this.respond(reply, text),
      tasks: this.options.tasks?.(),
      openTask: this.options.openTask,
      replyLinkPending: () => this.replyLinkPending(reply.notification_id),
      ...(this.options.answerSecret ? { answerSecret: (request: OperatorReply, answer: Parameters<SecretAnswerer>[1]) => this.answerSecret(request, answer) } : {}),
      ...(this.options.machine ? { machine: this.options.machine } : {}),
      pinned,
    };
    return context;
  }

  private earlierQuestion(reply: OperatorReply): string | undefined {
    if (!reply.reply_to_session || reply.reply_to === null) return undefined;
    const entry = this.history.earlierSessions().find((entry) => entry.session === reply.reply_to_session);
    const question = entry?.events.find((event) => event.kind === "send" && event.value.notificationId === reply.reply_to);
    return question?.kind === "send" ? sentMessageLabel(question.value.text) : undefined;
  }

  private turnSignature(turn: ThreadTurn): string {
    const reply = turn.event.kind === "reply" ? turn.event.value : undefined;
    const answered = reply?.kind === "ask" || reply?.kind === "secret" ? this.history.answered(reply.notification_id) : undefined;
    const waiting = reply?.kind === "blocker" ? this.history.waiting().some((item) => item.notification_id === reply.notification_id) : undefined;
    const pinned = reply?.kind === "ask" ? this.history.pinnedAsk()?.notification_id === reply.notification_id : undefined;
    const retired = reply?.kind === "ask" || reply?.kind === "blocker" || reply?.kind === "secret" ? this.history.retirement(reply.notification_id) : undefined;
    const delivered = turn.event.kind === "send" ? this.history.showsDeliveryStatus(turn.event.value) : undefined;
    const held = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.controlHeld?.() === true : undefined;
    const holder = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.controlHolder?.() : undefined;
    const live = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.sessionLive?.() === true : undefined;
    const settled = turn.event.kind === "send" && turn.event.value.state === "unconfirmed" ? this.history.repliedSince(turn.event.value) : undefined;
    const review = settled === false ? [...this.reviewedRuns].join(",") : undefined;
    const earlierQuestion = reply?.reply_to_session ? this.earlierQuestion(reply) : undefined;
    const confirming = turn.event.kind === "send" && turn.event.value.state === "sending" ? this.history.awaitsConfirmation(turn.event.value) : undefined;
    return JSON.stringify([turn.event, earlierQuestion, answered && [answered.id, answered.state, answered.text], waiting, pinned, retired, delivered, held, holder, settled, live, review, confirming]);
  }

  private linkSignature(turn: ThreadTurn): string {
    const reply = turn.event.kind === "reply" ? turn.event.value : undefined;
    if (!reply) return "";
    const linkAnswer = /reply:/i.test(reply.message) ? replyLinksAnswer(this.history.events, reply.notification_id) : undefined;
    const taskIds = [...reply.message.matchAll(/\]\((task:[^\n)]+)\)/gi)].flatMap(match => {
      const link = parseReplyLink(match[1]!);
      return link?.kind === "task" ? [link.id] : [];
    });
    const tasks = taskIds.length ? this.options.tasks?.() : undefined;
    const linkTasks = [...new Set(taskIds)].map(id => {
      const task = tasks?.find(task => task.id === id);
      return [id, task?.status, task?.delivery_state];
    });
    return JSON.stringify([linkAnswer, linkTasks, this.replyLinkPending(reply.notification_id)]);
  }

  private renderEmpty(show: boolean, loading = false): void {
    this.empty.hidden = !show;
    this.msgs.hidden = show;
    if (!show) { this.empty.replaceChildren(); delete this.empty.dataset.signature; delete this.empty.dataset.state; return; }
    const { supervisor, machine, project } = this.options;
    const copy = emptyThreadCopy({ project, machine, connection: this.options.connection?.(), resolved: !loading });
    if (copy.state === "loading") {
      if (this.empty.dataset.state === "loading") return;
      this.empty.dataset.state = "loading";
      delete this.empty.dataset.signature;
      const since = this.options.openingSince?.();
      const delay = since === undefined ? OPENING_MOTION_DELAY_MS : OPENING_MOTION_DELAY_MS - (Date.now() - since);
      this.empty.replaceChildren(openingLine(this.element.ownerDocument, CONVERSATION_OPENING, delay));
      return;
    }
    this.empty.dataset.state = copy.state;
    const echo = this.options.echo?.()?.trim() || "";
    const activity = this.options.activity?.();
    const activityText = activity ? emptyCardActivityText(activity, Date.now()) : "";
    const harness = this.options.harness?.();
    const signature = JSON.stringify([supervisor, machine, project, harness, echo, activityText, copy.said]);
    if (this.empty.dataset.signature === signature) return;
    this.empty.dataset.signature = signature;
    const document = this.element.ownerDocument;
    const avatar = document.createElement("template");
    avatar.innerHTML = providerAvatarMarkup({ harness, fallback: machineMonogram(machine || supervisor), className: "mono" });
    const mono = avatar.content.firstElementChild as HTMLElement; mono.setAttribute("aria-hidden", "true");
    const name = document.createElement("b"); name.textContent = project || supervisor; name.title = project || supervisor;
    if (!project) name.className = "codename";
    const where = document.createElement("span"); where.className = "proj2"; where.dataset.testid = "proj2";
    where.title = [machine, project ? supervisor : undefined].filter(Boolean).join(" · ");
    const host = document.createElement("span"); host.className = "proj2-machine"; host.innerHTML = hostMarkup(machine ?? "");
    if (machine) where.append(host);
    if (project) {
      const secondary = document.createElement("span"); secondary.className = "codename"; secondary.dataset.testid = "codename"; secondary.textContent = supervisor;
      const separator = document.createElement("span"); separator.className = "proj2-sep"; separator.textContent = " · ";
      where.append(...(machine ? [separator] : []), secondary);
    }
    const said = document.createElement("p"); said.className = "said"; said.setAttribute("role", "status");
    said.textContent = copy.said;
    const children: HTMLElement[] = [mono, name, where, said];
    if (activityText) {
      const foot = document.createElement("p"); foot.className = "empty-foot";
      const live = document.createElement("span"); live.className = "empty-activity"; live.dataset.testid = "empty-activity"; live.textContent = activityText; foot.append(live);
      children.push(foot);
    }
    if (echo) { const quiet = document.createElement("div"); quiet.className = "quiet"; quiet.textContent = echo; children.push(quiet); }
    this.empty.replaceChildren(...children);
    if (typeof requestAnimationFrame !== "undefined") requestAnimationFrame(() => this.fitEmptyMeta());
  }

  private renderEarlier(threadEmpty: boolean): void {
    const sessions = this.history.earlierSessions();
    this.earlier.hidden = sessions.length === 0;
    if (threadEmpty) { if (this.empty.nextElementSibling !== this.earlier) this.empty.after(this.earlier); }
    else if (this.earlier.nextElementSibling !== this.loadEarlier) this.loadEarlier.before(this.earlier);
    const now = Date.now();
    const signature = JSON.stringify(sessions.map((entry) => [entry.session, entry.lastAt, entry.events.map((event) => event.kind === "send" ? [event.value.notificationId, event.value.text] : [event.value.notification_id, event.value.message])]).concat([dayLabel(now, now)]));
    if (this.earlier.dataset.signature === signature) return;
    this.earlier.dataset.signature = signature;
    const document = this.element.ownerDocument;
    const open = new Set([...this.earlier.querySelectorAll<HTMLDetailsElement>("details[open]")].map((node) => node.dataset.session));
    this.earlier.replaceChildren(...sessions.map((entry) => earlierSessionNode(document, entry, now, open.has(entry.session))));
  }

  private fitEmptyMeta(): void {
    const line = this.empty.querySelector<HTMLElement>(":scope > .proj2");
    if (!line || this.empty.hidden) return;
    const style = getComputedStyle(this.empty);
    fitMachineLine(line, this.empty.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight));
  }

  private supervisorPhrase(): string {
    return this.options.project ? `the ${this.options.project} supervisor` : "the supervisor";
  }

  refreshWorking(): void {
    if (this.disposed) return;
    const newest = this.history.visibleEvents().at(-1);
    const sending = newest?.kind === "send" && newest.value.state === "sending" && !newest.value.held;
    const phase = this.options.phase?.();
    const working = !this.options.sessionEnd?.() && (phase !== undefined || this.options.working?.() === true) && !sending;
    if (working !== this.nodes.has("working") || phaseSignature(phase) !== phaseSignature(this.phase)) this.update();
    else if (phase) this.syncPhase(this.nodes.get("working"), phase);
  }

  private renderItem(node: HTMLElement, item: ThreadItem): void {
    const rows = this.options.workRows;
    const signature = item.type === "working" ? phaseSignature(this.phase)
      : item.type === "work" ? (rows ? workSignature(item, rows) : "work") : signatureOf(item, (turn) => this.turnSignature(turn) + this.linkSignature(turn));
    if (node.dataset.signature === signature) {
      if (item.type === "working" && this.phase) this.syncPhase(node, this.phase);
      return;
    }
    node.dataset.signature = signature;
    switch (item.type) {
      case "day": node.className = "day"; node.dataset.testid = "day"; node.textContent = item.label; return;
      case "session": node.className = "session-divider"; node.textContent = item.label; return;
      case "history-end": node.className = "history-end"; node.dataset.testid = "history-end"; node.textContent = item.label; return;
      case "working": this.renderWorking(node); return;
      case "pairing": if (this.options.pairingHandlers) renderPairingCard(node, item.card, this.options.pairingHandlers); return;
      case "coalesce": this.renderCoalesce(node, item); return;
      case "group": this.renderGroup(node, item); return;
      case "work": if (rows) renderWork(node, item, rows, this.speakerOf(this.history.currentSession), (before) => this.holdWorkBlock(node, before)); return;
    }
  }

  private holdWorkBlock(node: HTMLElement, before: number): void {
    const drift = node.getBoundingClientRect().top - before;
    if (Math.abs(drift) >= 1) this.element.scrollTop += drift;
    this.lastKnownScrollTop = this.element.scrollTop;
    this.lastScrollHeight = this.element.scrollHeight;
    this.following = false;
    this.jump.hidden = shouldFollowTail(this.element);
    this.notePlace();
  }

  private renderWorking(node: HTMLElement): void {
    const document = node.ownerDocument;
    node.className = "turn working-turn";
    const phase = this.phase;
    const line = document.createElement("div"); line.className = phase?.unavailable ? "phase-line" : phase ? "working phase-line" : "working"; line.setAttribute("role", "status");
    if (line.classList.contains("working")) line.dataset.testid = "working";
    if (phase) { line.dataset.active = String(phase.active); line.dataset.state = phase.state; }
    const dots = document.createElement("span"); dots.className = "dots"; dots.dataset.testid = "dots"; dots.setAttribute("aria-hidden", "true");
    dots.append(document.createElement("i"), document.createElement("i"), document.createElement("i"));
    line.append(dots, document.createTextNode(phase?.label ?? "working"));
    if (phase?.elapsed !== undefined) {
      const clock = document.createElement("span"); clock.className = "phase-clock"; clock.setAttribute("role", "timer"); clock.setAttribute("aria-live", "off"); clock.textContent = phase.elapsed;
      line.append(document.createTextNode(" · "), clock);
    }
    if (phase?.step) {
      const step = document.createElement("span"); step.className = "phase-step"; step.dataset.testid = "phase-step"; step.textContent = phase.step;
      line.append(document.createTextNode(" · "), step);
    }
    if (phase?.lastActivityAt) line.append(document.createTextNode(" · Last activity "), document.createElement("time"));
    node.replaceChildren(line);
    if (phase) this.syncPhase(node, phase);
    if (phase && this.phaseClock === undefined) {
      this.phaseClock = setInterval(() => { if (this.element.isConnected) this.refreshWorking(); }, 1000);
    }
  }

  private syncPhase(node: HTMLElement | undefined, phase: PhaseLine): void {
    const clock = node?.querySelector(".phase-clock");
    if (clock && phase.elapsed !== undefined) clock.textContent = phase.elapsed;
    const time = node?.querySelector("time");
    if (time && phase.lastActivityAt && time.dateTime !== phase.lastActivityAt) {
      time.dateTime = phase.lastActivityAt;
      time.textContent = new Date(phase.lastActivityAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" });
    }
  }

  private renderCoalesce(node: HTMLElement, item: ThreadCoalesce): void {
    const document = node.ownerDocument;
    const expanded = this.expanded.has(item.key);
    node.className = "turn coalesce-turn";
    const spokenStatus = this.spokenSpeakerOf(item.session);
    speaker(node, `${spokenStatus.name}, status`, item.time, item.clockAhead, spokenStatus.description);
    const line = document.createElement("div"); line.className = "coalesce";
    line.dataset.testid = "coalesce";
    line.id = `coalesce-${item.key.replace(/[^\w-]/g, "-")}`;
    line.dataset.count = String(item.count);
    line.dataset.expanded = String(expanded);
    if (expanded) {
      line.append(...item.replies.map((reply) => { const p = document.createElement("p"); appendInline(document, p, reply.message); return p; }));
    } else {
      appendInline(document, line, coalesceText(item));
      line.title = item.replies.map((reply) => plainTextMarkdown(reply.message)).join("\n");
    }
    const more = document.createElement("button"); more.type = "button"; more.className = "coalesce-expand";
    more.textContent = expanded ? "Show less" : "Show full update";
    more.setAttribute("aria-expanded", String(expanded));
    more.setAttribute("aria-controls", line.id);
    more.hidden = !expanded && item.count < 2;
    more.onclick = () => {
      if (this.expanded.has(item.key)) this.expanded.delete(item.key); else this.expanded.add(item.key);
      this.renderCoalesce(node, item);
      node.querySelector<HTMLButtonElement>(".coalesce-expand")?.focus();
    };
    node.replaceChildren(line, more);
    if (item.time) node.append(timeElement(document, item.time, item.clockAhead));
    if (more.hidden && typeof requestAnimationFrame !== "undefined") requestAnimationFrame(() => syncClampPill(node));
  }

  private renderGroup(node: HTMLElement, group: ThreadGroup): void {
    const document = node.ownerDocument;
    node.className = `turn ${group.side === "you" ? "you" : "sup"}`;
    const spoken = group.side === "you" ? { name: "You" } : this.spokenSpeakerOf(group.turns[0]?.event.session);
    speaker(node, group.turns[0]?.kind === "progress" ? `${spoken.name}, progress` : spoken.name, group.time, group.clockAhead, "description" in spoken ? spoken.description : undefined);
    const existing = new Map<string, HTMLElement>();
    for (const child of node.querySelectorAll<HTMLElement>(":scope > [data-key]")) existing.set(child.dataset.key!, child);
    const children: HTMLElement[] = [];
    const active = document.activeElement;
    let refocus: { bubble: HTMLElement; className: string } | undefined;
    for (const turn of group.turns) {
      const run = this.unconfirmedByKey.get(turn.key);
      const signature = this.turnSignature(turn) + (run ? JSON.stringify(run) : "");
      let bubble = existing.get(turn.key);
      let sheets: HTMLElement[] = [];
      const links = this.linkSignature(turn);
      if (bubble && bubble.dataset.signature === signature) {
        if (turn.event.kind === "reply" && bubble.dataset.links !== links) hydrateLinks([bubble], turn.event.value, this.context(document, turn, turn.event.value));
        for (let index = 0; ; index += 1) { const sheet = existing.get(`${turn.key}#${index}`); if (!sheet) break; sheets.push(sheet); }
      } else {
        const previous = bubble;
        const focusedClass = previous && active instanceof HTMLElement && previous.contains(active) ? active.className : undefined;
        if (turn.event.kind === "send") bubble = this.renderSend(document, turn, turn.event.value, run);
        else ({ bubble, sheets } = this.renderReply(document, turn, turn.event.value));
        if (previous) {
          if (previous.parentNode === node) previous.before(bubble);
          const fences = bubble.querySelectorAll<HTMLElement>(".code-frame");
          const images = bubble.querySelectorAll<HTMLElement>(REPLY_IMAGES);
          const nested = [...previous.querySelectorAll<HTMLElement>("[data-attachment-signature]")];
          [...bubble.querySelectorAll<HTMLElement>("[data-attachment-signature]")].forEach((sheet, index) => {
            const kept = nested[index];
            if (kept && kept.dataset.attachmentSignature === sheet.dataset.attachmentSignature) putInPlace(sheet, kept);
          });
          const cards = [...previous.querySelectorAll<HTMLElement>(".reply-file-card, .reply-file-pending")];
          for (const holder of bubble.querySelectorAll<HTMLElement>(".reply-file-pending")) {
            const kept = cards.findIndex((card) => card.dataset.filePath === holder.dataset.filePath);
            if (kept < 0) continue;
            const card = cards.splice(kept, 1)[0]!;
            if (card.matches(".reply-file-pending")) copyCollapsed(card, holder);
            else putInPlace(holder, card);
          }
          const pictures = [...previous.querySelectorAll<HTMLElement>(REPLY_IMAGES)];
          for (const image of images) {
            const kept = pictures.findIndex((drawn) => imageIdentity(drawn) === imageIdentity(image));
            if (kept >= 0) putInPlace(image, pictures.splice(kept, 1)[0]!);
          }
          const frames = [...previous.querySelectorAll<HTMLElement>(".code-frame:not(:has([data-rich-state='fallback']))")];
          for (const frame of fences) {
            const kept = frames.findIndex((drawn) => fenceIdentity(drawn) === fenceIdentity(frame));
            if (kept >= 0) putInPlace(frame, frames.splice(kept, 1)[0]!);
          }
          keepCollapsed(previous, bubble);
        }
        bubble.classList.add("conversation-turn");
        bubble.dataset.testid = "conversation-turn";
        bubble.dataset.key = turn.key;
        bubble.dataset.signature = signature;
        const attachments = turn.event.kind === "reply" ? turn.event.value.attachments : undefined;
        sheets = sheets.map((sheet, index) => {
          const key = `${turn.key}#${index}`;
          const payload = JSON.stringify(attachments?.[index]);
          const previous = existing.get(key);
          if (previous && previous.dataset.attachmentSignature === payload) return previous;
          sheet.classList.add("conversation-sheet"); sheet.dataset.key = key;
          sheet.dataset.attachmentSignature = payload;
          return sheet;
        });
        if (focusedClass !== undefined) refocus = { bubble, className: focusedClass };
      }
      bubble.dataset.links = links;
      bubble.classList.toggle("group-first", turn.first);
      bubble.classList.toggle("group-last", turn.last);
      children.push(bubble, ...sheets);
    }
    if (group.time) children.push(timeElement(document, group.time, group.clockAhead));
    reconcileChildren(node, children);
    if (refocus && !refocus.bubble.contains(document.activeElement)) landFocusIn(refocus.bubble, refocus.className);
  }

  private deriveUnconfirmedRuns(group: ThreadGroup): Map<number, UnconfirmedRun> {
    const runs = new Map<number, UnconfirmedRun>();
    const actionable = group.turns.map((turn) => turn.event.kind === "send" && turn.event.value.state === "unconfirmed" && !this.history.repliedSince(turn.event.value));
    for (let start = 0; start < actionable.length; ) {
      let end = start;
      while (end < actionable.length && actionable[end]) end += 1;
      if (end - start >= 2) {
        for (let index = start; index < end; index += 1) {
          const members = group.turns.slice(start, end).map((turn) => turn.key);
          const expanded = members.some((member) => this.reviewedRuns.has(member));
          runs.set(index, { count: end - start, last: index === end - 1, expanded, key: members[0]!, members });
        }
      }
      start = Math.max(end, start + 1);
    }
    return runs;
  }

  private toggleUnconfirmedReview(run: UnconfirmedRun, open: boolean): void {
    for (const member of run.members) if (open) this.reviewedRuns.add(member); else this.reviewedRuns.delete(member);
    this.update();
    const first = [...this.msgs.querySelectorAll<HTMLElement>(".conversation-turn")].find((node) => node.dataset.key === run.key);
    if (open) { if (first) landFocusIn(first, "conversation-retry"); return; }
    const notice = [...this.msgs.querySelectorAll<HTMLElement>(".conversation-review")].find((button) => button.dataset.run === run.key) ?? this.msgs.querySelector<HTMLElement>(".conversation-review");
    notice?.focus({ preventScroll: true });
  }

  private renderSend(document: Document, turn: ThreadTurn, send: ConversationSend, run?: UnconfirmedRun): HTMLElement {
    const command = send.deviceLabel === "Terminal" && !send.stamped ? nativeCommandReceipt(send.text) : undefined;
    if (command) {
      const receipt = document.createElement("div"); receipt.className = "native-command-receipt phase-line";
      const label = document.createElement("span"); label.textContent = command.label;
      const body = document.createElement("code"); body.textContent = command.text;
      receipt.append(label, document.createTextNode(" · "), body);
      return receipt;
    }
    const bubble = document.createElement("div");
    bubble.className = "bub";
    bubble.dataset.state = send.state;
    if (send.deviceLabel) {
      const origin = document.createElement("span");
      origin.className = "conversation-send-origin";
      origin.textContent = `from ${send.deviceLabel}`;
      bubble.append(origin);
    }
    const { text, attachments } = sentAttachments(send.text);
    bubble.append(...paragraphs(document, text));
    if (attachments.length) {
      const reply: OperatorReply = { notification_id: send.notificationId ?? 0, reply_to: null, message: text, summary: "", device_id: "", attachments };
      const context = this.context(document, turn, reply);
      const renderer = turnRenderers.get("attachment");
      for (const attachment of attachments) {
        if (renderer) bubble.append(renderer(reply, { ...context, attachment }));
        else {
          const link = document.createElement("a"); link.href = `#artifact:${encodeURIComponent(attachment.artifact_id)}`;
          link.textContent = attachment.name; bubble.append(link);
        }
      }
    }
    if (send.state === "sending") {
      const state = document.createElement("span");
      state.className = `conversation-delivery${send.held ? " conversation-held" : ""}`; state.setAttribute("role", "status");
      state.dataset.testid = send.held ? "conversation-held" : "conversation-delivery";
      state.textContent = send.held ? "Waiting for the connection — auto-sends for up to 2 minutes; after that, choose Retry."
        : this.history.awaitsConfirmation(send) ? `Waiting for ${(this.options.machine && machineName(this.options.machine)) || "the machine"} to confirm…`
          : "Sending…";
      bubble.append(state);
      if (send.held && this.options.cancelMessage) {
        const cancel = document.createElement("button");
        cancel.type = "button"; cancel.className = "conversation-edit conversation-cancel";
        cancel.textContent = "Cancel"; cancel.setAttribute("aria-label", "Cancel waiting message");
        cancel.onclick = () => this.options.cancelMessage?.(send);
        bubble.append(cancel);
      }
    } else if (this.history.showsDeliveryStatus(send)) {
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-delivered"; state.setAttribute("role", "status");
      state.dataset.testid = "conversation-delivered";
      const delivered = send.state === "delivered";
      if (delivered) {
        const tick = document.createElement("template"); tick.innerHTML = TICK;
        state.append(tick.content.firstElementChild!);
      }
      const label = document.createElement("span");
      label.textContent = delivered ? "Delivered" : send.paneHold ?? "Queued for supervisor";
      if (!delivered && send.paneHold) state.classList.add("conversation-pane-hold");
      state.append(label);
      bubble.append(state);
    } else if (send.state === "unconfirmed" && run && !run.expanded) {
      bubble.dataset.grouped = run.last ? "last" : "member";
      if (run.last) {
        const state = document.createElement("span");
        state.className = "conversation-delivery conversation-refused conversation-unconfirmed"; state.setAttribute("role", "status");
        state.dataset.testid = "conversation-unconfirmed";
        const glyph = document.createElement("template"); glyph.innerHTML = WARN;
        const label = document.createElement("b"); label.textContent = `${run.count} messages not confirmed`; label.dataset.testid = "conversation-unconfirmed-count";
        const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
        const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason";
        reason.textContent = `Cassy couldn't confirm delivery to ${this.supervisorPhrase()}.`;
        const next = document.createElement("span"); next.className = "conversation-refused-next"; next.dataset.testid = "conversation-refused-next"; next.textContent = " Review them to retry.";
        reason.append(next);
        state.append(glyph.content.firstElementChild!, label, separator, reason);
        const actions = document.createElement("div"); actions.className = "conversation-actions";
        const review = document.createElement("button"); review.type = "button"; review.className = "conversation-review"; review.textContent = "Review";
        review.setAttribute("aria-label", `Review ${run.count} messages not confirmed`);
        review.setAttribute("aria-expanded", "false");
        review.dataset.run = run.key;
        review.onclick = () => this.toggleUnconfirmedReview(run, true);
        actions.append(review);
        bubble.append(state, actions);
      }
    } else if (send.state === "unconfirmed" && this.history.repliedSince(send)) {
      bubble.dataset.settled = "true";
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused conversation-unconfirmed conversation-settled"; state.setAttribute("role", "status");
      state.dataset.testid = "conversation-unconfirmed";
      const label = document.createElement("b"); label.textContent = "Not confirmed";
      const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason";
      reason.textContent = "The supervisor has replied since; send it again only if it missed this.";
      state.append(label, separator, reason);
      bubble.append(state);
      if (this.options.retryMessage) {
        const actions = document.createElement("div"); actions.className = "conversation-actions conversation-actions-quiet";
        const again = document.createElement("button"); again.type = "button"; again.className = "conversation-send-again"; again.textContent = "Send again";
        again.setAttribute("aria-label", "Send again: this message");
        again.onclick = () => this.options.retryMessage?.(send);
        actions.append(again);
        bubble.append(actions);
      }
    } else if (send.state === "unconfirmed") {
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused conversation-unconfirmed"; state.setAttribute("role", "status");
      state.dataset.testid = "conversation-unconfirmed";
      const glyph = document.createElement("template"); glyph.innerHTML = WARN;
      const label = document.createElement("b"); label.textContent = "Not confirmed";
      const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason";
      reason.textContent = `Cassy couldn't confirm delivery to ${this.supervisorPhrase()}.`;
      const next = document.createElement("span"); next.className = "conversation-refused-next"; next.dataset.testid = "conversation-refused-next"; next.textContent = " Retry sends it again.";
      reason.append(next);
      state.append(glyph.content.firstElementChild!, label, separator, reason);
      bubble.append(state);
      if (this.options.retryMessage) {
        const actions = document.createElement("div"); actions.className = "conversation-actions";
        const retry = document.createElement("button"); retry.type = "button"; retry.className = "conversation-retry"; retry.textContent = "Retry";
        retry.setAttribute("aria-label", "Retry sending");
        retry.onclick = () => this.options.retryMessage?.(send);
        actions.append(retry);
        bubble.append(actions);
      }
      if (run?.last) {
        const less = document.createElement("div"); less.className = "conversation-actions conversation-actions-quiet";
        const close = document.createElement("button"); close.type = "button"; close.className = "conversation-review-less conversation-send-again"; close.textContent = "Show less";
        close.setAttribute("aria-expanded", "true");
        close.onclick = () => this.toggleUnconfirmedReview(run, false);
        less.append(close);
        bubble.append(less);
      }
      this.dismissable(document, bubble, send);
    } else if (send.state === "error" && send.replaced) {
      bubble.dataset.replaced = "true";
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused conversation-replaced"; state.setAttribute("role", "status");
      const label = document.createElement("b"); label.textContent = "Not sent";
      const separator = document.createElement("span"); separator.textContent = " · ";
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason"; reason.textContent = "replaced by your edit";
      state.append(label, separator, reason);
      bubble.append(state);
    } else if (send.state === "error") {
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused"; state.setAttribute("role", "status");
      const glyph = document.createElement("template"); glyph.innerHTML = WARN;
      const label = document.createElement("b"); label.textContent = "Not sent";
      const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
      const plain = refusal(send.error);
      const resolved = plain.action === "take-control" && this.options.controlHeld?.() === true;
      const holder = plain.action === "take-control" && !resolved ? this.options.controlHolder?.() : undefined;
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason"; reason.textContent = resolved ? "This device controls the session now." : plain.reason;
      const next = document.createElement("span"); next.className = "conversation-refused-next"; next.dataset.testid = "conversation-refused-next";
      const sessionBack = plain.action === "await-session" && this.options.sessionLive?.() === true;
      next.textContent = resolved || sessionBack ? " Retry to send it." : holder ? ` ${holder} is in control. Take control when it's released, then retry.` : ` ${plain.next}`;
      reason.append(next);
      state.append(glyph.content.firstElementChild!, label, separator, reason);
      bubble.append(state);
      const actions = document.createElement("div"); actions.className = "conversation-actions";
      if (plain.action === "take-control" && !resolved && this.options.takeControl) {
        const take = document.createElement("button"); take.type = "button"; take.className = "conversation-take-control";
        if (holder) {
          take.textContent = `Waiting for ${holder}`;
          take.setAttribute("aria-label", `Waiting for ${holder} to release control`);
          take.setAttribute("aria-disabled", "true");
          take.dataset.waiting = "true";
        } else {
          take.textContent = "Take control";
          take.setAttribute("aria-label", "Take control of the session");
          take.onclick = () => this.options.takeControl?.(send);
        }
        actions.append(take);
      }
      if (this.options.editMessage) {
        const edit = document.createElement("button"); edit.type = "button"; edit.className = "conversation-edit"; edit.textContent = "Edit";
        edit.setAttribute("aria-label", "Edit message");
        edit.onclick = () => this.options.editMessage?.(send.text, send);
        actions.append(edit);
      }
      if (this.options.retryMessage) {
        const retry = document.createElement("button"); retry.type = "button"; retry.className = "conversation-retry"; retry.textContent = "Retry";
        retry.setAttribute("aria-label", "Retry sending");
        if (holder) {
          retry.setAttribute("aria-disabled", "true");
          retry.setAttribute("aria-description", `Waiting for ${holder} to release control`);
          retry.dataset.waiting = "true";
        } else {
          retry.onclick = () => this.options.retryMessage?.(send);
        }
        actions.append(retry);
      }
      if (actions.childElementCount) bubble.append(actions);
      this.dismissable(document, bubble, send);
    }
    return bubble;
  }

  private dismissable(document: Document, bubble: HTMLElement, send: ConversationSend): void {
    bubble.dataset.swipe = "dismiss";
    const dismiss = document.createElement("button"); dismiss.type = "button"; dismiss.className = "conversation-dismiss";
    dismiss.setAttribute("aria-label", send.state === "unconfirmed" ? "Dismiss this notice" : "Dismiss unsent message");
    dismiss.title = "Dismiss";
    dismiss.innerHTML = CLOSE;
    dismiss.onclick = () => this.dismissSend(send, bubble);
    bubble.append(dismiss);
    bindSwipeDismiss(bubble, { onDismiss: () => this.dismissSend(send, bubble) });
  }

  private renderReply(document: Document, turn: ThreadTurn, reply: OperatorReply): { bubble: HTMLElement; sheets: HTMLElement[] } {
    const kind = reply.kind ?? "answer";
    const context = this.context(document, turn, reply);
    const custom = kind === "ask" || kind === "blocker" || kind === "secret" ? turnRenderers.get(kind)?.(reply, context) : undefined;
    const sheetRenderer = turnRenderers.get("attachment");
    const sheets: HTMLElement[] = [];
    const bubble = custom ?? document.createElement("div");
    if (!custom) {
      const body = () => renderBody(document, reply, context, { attachments: sheetRenderer ? "none" : "inline" });
      bubble.className = kind === "receipt" ? "bub receipt" : kind === "progress" ? "bub progress" : "bub";
      if (kind === "receipt") {
        const tick = document.createElement("template"); tick.innerHTML = TICK;
        const text = document.createElement("div"); text.className = "receipt-text"; text.append(...body());
        bubble.append(tick.content.firstElementChild!, text);
      } else {
        bubble.append(...body());
      }
      if (sheetRenderer) for (const attachment of reply.attachments ?? []) sheets.push(sheetRenderer(reply, { ...context, attachment }));
      if (sheets.length && !bubble.textContent?.trim() && !bubble.querySelector(".evi")) bubble.classList.add("bub-empty");
    }
    bubble.dataset.kind = kind;
    if (reply.device_persisted !== undefined) {
      bubble.dataset.stored = reply.device_persisted ? "true" : "false";
      if (!reply.device_persisted && reply.device_store_failed) {
        const receipt = document.createElement("small");
        receipt.className = "reply-storage-receipt"; receipt.dataset.testid = "reply-storage-receipt";
        receipt.textContent = "Not kept on this device yet";
        bubble.append(receipt);
      }
    }
    bubble.dataset.replyTo = reply.reply_to === null ? "" : String(reply.reply_to);
    if (reply.reply_to_session) bubble.prepend(earlierReplyQuote(document, reply.reply_to_session, this.earlierQuestion(reply)));
    return { bubble, sheets };
  }

  private syncReplyFolds(): void {
    for (const bubble of this.msgs.querySelectorAll<HTMLElement>(".bub.conversation-turn[data-key]")) {
      const rule = this.foldReplies.get(bubble.dataset.key!);
      if (!rule) continue;
      const body = bubble.querySelector(":scope > .reply-fold-content") ?? bubble;
      const keepVisible = [...body.children].some(node => markdownKeepsVisible.has(node)) || showsHtmlFile(bubble);
      syncReplyFold(bubble, rule.key, rule.eligible && !keepVisible, () => this.holdPlace());
    }
  }

  /** For a control that resizes the thread under the reader's hand: call before the change, and the result after it. */
  private holdPlace(): () => void {
    this.following = false;
    this.placePending = false;
    const top = this.element.scrollTop;
    return () => {
      this.element.scrollTop = top;
      this.lastKnownScrollTop = this.element.scrollTop;
      this.lastScrollHeight = this.element.scrollHeight;
      this.jump.hidden = false;
      this.notePlace();
    };
  }

  followTail(): void {
    if (this.disposed) return;
    this.following = true;
    this.pin();
  }

  private pinUnlessUnseen(): void {
    if (this.pinDeferred) return;
    if (Math.abs(this.element.scrollTop - this.lastKnownScrollTop) <= 1) { this.pin(); return; }
    this.pinDeferred = true;
    requestAnimationFrame(() => {
      if (this.disposed || !this.pinDeferred) return;
      this.pinDeferred = false;
      if (this.following) this.pin();
    });
  }

  private pin(): void {
    this.element.scrollTop = this.element.scrollHeight;
    this.lastKnownScrollTop = this.element.scrollTop;
    this.lastScrollHeight = this.element.scrollHeight;
    this.jump.hidden = true;
    if (this.pinPending) return;
    this.pinPending = true;
    requestAnimationFrame(() => {
      if (this.disposed) return;
      if (this.following) {
        this.element.scrollTop = this.element.scrollHeight;
        // Late preview layout can shrink this pin before another resize.
        // Its queued scroll must compare against this position, not the
        // synchronous pin's older offset and appear to be a reader's scroll.
        this.lastKnownScrollTop = this.element.scrollTop;
        this.lastScrollHeight = this.element.scrollHeight;
      }
      requestAnimationFrame(() => { this.pinPending = false; });
    });
  }

  dispose(): void { this.disposed = true; clearInterval(this.phaseClock); this.threadScroll.dispose(); this.resize?.disconnect(); this.contentChanges?.disconnect(); this.element.remove(); this.pinned.remove(); this.unsent.remove(); this.jump.remove(); }
}

function syncClampPill(node: HTMLElement): void {
  const line = node.querySelector<HTMLElement>(":scope > .coalesce");
  const more = node.querySelector<HTMLButtonElement>(":scope > .coalesce-expand");
  if (!line || !more || !line.isConnected || line.dataset.expanded === "true" || Number(line.dataset.count) > 1) return;
  more.hidden = !(line.scrollHeight > line.clientHeight + 1);
}

function documentActiveKey(root: HTMLElement): string | undefined {
  const active = root.ownerDocument.activeElement;
  return active instanceof HTMLElement && root.contains(active) ? active.closest<HTMLElement>("[data-key]")?.dataset.key : undefined;
}

function signatureOf(item: ThreadItem, turnSignature: (turn: ThreadTurn) => string): string {
  switch (item.type) {
    case "day": return `day:${item.label}`;
    case "session": return `session:${item.label}`;
    case "history-end": return "history-end";
    case "working": return "working";
    case "pairing": return `pairing:${item.card.url}:${item.card.expired}`;
    case "coalesce": return JSON.stringify([item.count, item.latest, item.time, item.clockAhead === true, item.replies.map((reply) => reply.notification_id)]);
    case "work": return `work:${item.events.length}`;
    case "group": return JSON.stringify([item.side, item.time, item.clockAhead === true, item.turns.map((turn) => [turn.key, turn.first, turn.last, turnSignature(turn)])]);
  }
}

function speaker(node: HTMLElement, who: string, time: string | undefined, clockAhead = false, description?: string): void {
  node.setAttribute("role", "group");
  node.setAttribute("aria-label", joinSpoken([who, time, clockAhead && CLOCK_AHEAD]));
  if (description) node.setAttribute("aria-description", description); else node.removeAttribute("aria-description");
}

export const CLOCK_AHEAD = "machine clock ahead";
const CLOCK_AHEAD_TITLE = "This machine's clock is ahead of yours, so this shows when the message arrived.";

function timeElement(document: Document, time: string, clockAhead: boolean | undefined): HTMLElement {
  const element = document.createElement("time"); element.textContent = time; element.setAttribute("aria-hidden", "true");
  if (clockAhead) {
    element.title = CLOCK_AHEAD_TITLE;
    const hint = document.createElement("span"); hint.className = "clock-ahead"; hint.dataset.testid = "clock-ahead"; hint.textContent = ` · ${CLOCK_AHEAD}`;
    element.append(hint);
  }
  return element;
}

function paragraphs(document: Document, text: string): HTMLElement[] {
  return text.split(/\n{2,}/).map((chunk) => chunk.trim()).filter(Boolean).map((chunk) => {
    const p = document.createElement("p"); appendEmojiText(document, p, chunk); return p;
  });
}

function putInPlace(fresh: HTMLElement, drawn: HTMLElement): void {
  placeBefore(fresh.parentElement!, drawn, fresh);
  fresh.remove();
}

// A comparison moves whole: its divider and its shape come from the images it already loaded.
const REPLY_IMAGES = ".image-compare, .markdown-image:not(.image-compare *)";
function imageIdentity(node: HTMLElement): string {
  const images = node.matches(".markdown-image") ? [node] : [...node.querySelectorAll<HTMLElement>(".markdown-image")];
  return JSON.stringify(images.map((image) => image.dataset.imageSource));
}

function fenceIdentity(frame: HTMLElement): string {
  const pre = frame.querySelector<HTMLElement>("pre");
  return JSON.stringify([frame.querySelector(".code-frame-label")?.textContent, pre?.dataset.fence, pre?.textContent]);
}

function hydrateLinks(nodes: readonly HTMLElement[], reply: OperatorReply, context: TurnRenderContext | undefined): void {
  hydrateReplyLinks(nodes, {
    answer: () => context?.history ? replyLinksAnswer(context.history.events, reply.notification_id) : undefined,
    pending: context?.replyLinkPending,
    respond: context?.respond ? text => context.respond!(reply, text) : undefined,
    tasks: context?.tasks,
    openTask: context?.openTask,
  });
}

function showsHtmlFile(bubble: HTMLElement): boolean {
  return [...bubble.querySelectorAll<HTMLElement>("[data-file-path]")].some(node => /\.html?$/i.test(node.dataset.filePath!) && !node.closest(".reply-markdown-document"));
}

const markdownKeepsVisible = new WeakSet<Element>();

export function renderBody(document: Document, reply: OperatorReply, context?: TurnRenderContext, options: { attachments?: "inline" | "none" } = {}): HTMLElement[] {
  const nodes: HTMLElement[] = [];
  for (const block of messageBlocks(reply.message)) {
    if (block.type === "text") { nodes.push(...renderMarkdown(document, block.text)); continue; }
    const table = document.createElement("div"); table.className = "evi"; table.dataset.testid = "evi";
    const actions = document.createElement("div"); actions.className = "evi-actions";
    const status = document.createElement("span"); status.className = "evi-status"; status.setAttribute("role", "status"); status.setAttribute("aria-atomic", "true");
    let copyStatusTimer: ReturnType<typeof setTimeout> | undefined;
    const scroll = document.createElement("div"); scroll.className = "evi-scroll"; scrollRegion(scroll, { role: "region", name: "Scrollable evidence table" });
    const native = document.createElement("table"); native.className = "evi-body";
    const columns = Math.max(block.table.header?.length ?? 0, ...block.table.rows.map((row) => row.length));
    table.dataset.columns = String(columns);
    const body = document.createElement("tbody");
    const evidence = (text: string): boolean => /^(?:[+-]?\d[\d,.]*(?:\s*(?:%|ms|s|x))?|(?:\d+\s+)?(?:pass(?:ed)?|ok|green|✓|flakes?|flaky|warn(?:ing)?|skipped|fail(?:ed)?|error|red))$/i.test(plainTextMarkdown(text).trim());
    const evidenceColumns = Array.from({ length: columns }, (_, index) => {
      const values = block.table.rows.map(row => row[index] ?? "").filter(value => value.trim());
      return values.length > 0 && values.every(evidence);
    });
    const alignments = evidenceColumns.map((numeric, index) => block.table.align?.[index] ?? (numeric ? "right" : "left"));
    const row = (cells: string[], head: boolean): HTMLElement => {
      const line = document.createElement("tr"); line.className = head ? "evi-row evi-head" : "evi-row";
      for (let index = 0; index < columns; index += 1) {
        const text = cells[index] ?? "";
        const header = head && text.trim() !== "";
        const cell = document.createElement(header ? "th" : "td"); if (header) cell.setAttribute("scope", "col");
        appendInline(document, cell, text);
        cell.dataset.align = alignments[index]!;
        if (evidenceColumns[index]) cell.classList.add("evi-number");
        else if (index === 0 && /^\S{1,32}$/.test(plainTextMarkdown(text).trim())) cell.classList.add("evi-id");
        const tone = head ? undefined : cellTone(plainTextMarkdown(text)); if (tone) { cell.classList.add(tone); cell.dataset.testid = tone; }
        line.append(cell);
      }
      return line;
    };
    if (block.table.header) {
      const head = document.createElement("thead"); head.append(row(block.table.header, true)); native.append(head);
    }
    for (const cells of block.table.rows) body.append(row(cells, false));
    native.append(body); scroll.append(native);
    // Capture formatted cell text before file cards replace paths and labels with controls.
    const csv = tableCsv([...native.rows].map(row => [...row.cells].map(cell => cell.textContent ?? "")));
    for (const format of ["Markdown", "CSV"] as const) {
      const copy = document.createElement("button"); copy.type = "button"; copy.textContent = `Copy ${format}`;
      copy.addEventListener("click", () => {
        clearTimeout(copyStatusTimer);
        void (async () => {
          copy.disabled = true; status.textContent = "Copying…";
          try {
            const clipboard = document.defaultView?.navigator.clipboard;
            if (!clipboard?.writeText) throw new Error("Clipboard unavailable");
            await clipboard.writeText(format === "Markdown" ? block.source : csv);
            status.textContent = `${format} copied`;
            copyStatusTimer = setTimeout(() => { status.textContent = ""; }, 2000);
          } catch { status.textContent = "Copy failed. Select the table and copy manually, or try again."; }
          finally { copy.disabled = false; }
        })();
      });
      actions.append(copy);
    }
    table.append(scroll, actions, status);
    nodes.push(table);
  }
  for (const node of nodes) {
    const selector = '.markdown-callout[data-kind="warning"], .markdown-callout[data-kind="caution"], .code-frame, .evi';
    if (node.matches(selector) || node.querySelector(selector)) markdownKeepsVisible.add(node);
  }
  hydrateLinks(nodes, reply, context);
  if (options.attachments === "none") return withReplyImages(nodes, context);
  const sheet = turnRenderers.get("attachment");
  for (const attachment of reply.attachments ?? []) {
    if (sheet && context) { nodes.push(sheet(reply, { ...context, attachment })); continue; }
    const row = document.createElement("div"); row.className = "conversation-attachment";
    const link = document.createElement("a"); link.href = `#artifact:${encodeURIComponent(attachment.artifact_id)}`; link.dataset.artifactId = attachment.artifact_id; link.textContent = attachment.name; link.title = `${attachment.mime} · ${attachment.size_bytes} bytes`;
    row.append(link); nodes.push(row);
  }
  return withReplyImages(nodes, context);
}

function withReplyImages(nodes: HTMLElement[], context: TurnRenderContext | undefined): HTMLElement[] {
  const resolve = replyImageResolver;
  const resolveMedia = (reference: string, page?: boolean) => context && resolve ? resolve(reference, context, page) : Promise.resolve(undefined);
  hydrateReplyImages(nodes, resolveMedia);
  hydrateReplyFiles(nodes, resolveMedia);
  hydrateReplyFences(nodes, resolveMedia);
  return nodes;
}

export type { ConversationEvent };
