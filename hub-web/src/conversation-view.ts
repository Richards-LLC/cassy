import { appendEmojiText } from "./emoji-text";
import { updateCommandReceipts, type CommandReceipt, type CommandKey } from "./supervisor-commands";
import { nativeCommandReceipt, sentAttachments, sentMessageLabel } from "./sent-attachments";
import { fitMachineLine, hostMarkup, sessionEndSummary } from "./conversation-shell";
import { joinSpoken, spokenSupervisor, supervisorDescription } from "./spoken-names";
import { machineMonogram } from "./machine-accent";
import { providerAvatarMarkup } from "./provider-mark";
import { appendInline, plainTextMarkdown, renderMarkdown } from "./markdown-renderer";
import { hydrateReplyFences, hydrateReplyFiles, hydrateReplyImages } from "./reply-images";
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

/** What re-renders the working line; elapsed and last-activity text change in place. */
function phaseSignature(phase?: PhaseLine): string {
  return JSON.stringify([phase?.label, phase?.state, phase?.step, phase?.active, phase?.unavailable, phase?.elapsed !== undefined, phase?.lastActivityAt !== undefined]);
}

/**
 * Pebble thread (cas-d167). The conversation shows only operator turns and
 * supervisor→operator turns; the live pane never appears here — its raw text
 * is the header's read-only Raw output drawer (cas-0546).
 */

/** What a kind-specific renderer receives. */
/** A message's place in a run of unconfirmed messages shown as one notice (cas-b00c). */
/**
 * `key`: the run's first message, and `members` every message in it
 * (cas-ca7f): Review opens this run only, and the run stays open while any
 * message the operator opened it on is still in it (dismissing one must not
 * close the rest).
 */
type UnconfirmedRun = { count: number; last: boolean; expanded: boolean; key: string; members: string[] };

export interface TurnRenderContext {
  readonly document: Document;
  readonly turn: ThreadTurn;
  readonly reply: OperatorReply;
  readonly supervisor: string;
  /** How a screen reader names this turn's supervisor: "cas-src supervisor" (cas-d8a5, journey F32). */
  readonly spokenSupervisor?: string;
  /** Renders the message body (prose + evidence tables) the way a plain bubble would. */
  readonly body: () => HTMLElement[];
  /** Set for the `attachment` kind: the artifact this call renders. */
  readonly attachment?: ArtifactRef;
  /** The thread's history: lets an ask read the send that answered it. */
  readonly history?: ConversationHistory;
  /** Sends `text` as the operator's reply to `reply` (in_reply_to = its notification_id). Absent when this view cannot send. */
  readonly respond?: (reply: OperatorReply, text: string) => void | Promise<void>;
  readonly tasks?: readonly ProgressTask[];
  readonly openTask?: (id: string) => void;
  readonly replyLinkPending?: () => boolean;
  /** Answers a secret request over the hub's secrets route, never as a message (cas-1996). Absent when this view cannot send. */
  readonly answerSecret?: SecretAnswerer;
  /** The machine this thread's session runs on, as the operator knows it. */
  readonly machine?: string;
  /** True when rendering the copy pinned above the composer rather than the one in the flow. */
  readonly pinned?: boolean;
}

/**
 * Kinds a sibling can own. `ask` and `blocker` are supervisor turn kinds
 * (Pebble 3, the fused-tray objects); `attachment` is called once per artifact
 * on any turn that carries one (Pebble 4, the dog-eared sheet).
 */
export type RenderableKind = "ask" | "blocker" | "secret" | "attachment";
/** cas-2f55: when a saved secret is deleted; absent uses the project setting (keep by default). */
export type SecretAutoDelete = "keep" | "after_use" | "1h" | "24h";
/** Saves (`value`) or declines a secret request; resolves with where the hub saved it and when it deletes it. */
export type SecretAnswerer = (request: OperatorReply, answer: { value: string; auto_delete?: SecretAutoDelete } | { decline: true }) => Promise<{ path?: string; auto_delete?: string | null }>;
export type TurnRenderer = (event: OperatorReply, context: TurnRenderContext) => HTMLElement;

const turnRenderers = new Map<RenderableKind, TurnRenderer>();

/**
 * Render hook keyed on kind — the extension point for Pebble 3 and 4.
 *
 *   registerTurnRenderer("ask", (reply, ctx) => …)        // owns the turn's silhouette
 *   registerTurnRenderer("blocker", (reply, ctx) => …)
 *   registerTurnRenderer("attachment", (reply, ctx) => …) // owns one artifact row; ctx.attachment is set
 *
 * For `ask`/`blocker` the returned element replaces the plain bubble; the view
 * still wraps it in the group's `.turn` column, so alignment, grouping and the
 * once-per-group timestamp stay the view's job, and it still stamps
 * `data-kind`/`data-reply-to`. For `attachment` the returned element replaces
 * the default link row inside the bubble. Without a registration, ask and
 * blocker fall back to a plain `.bub[data-kind]` and attachments to a link.
 * Returns a function that removes the registration.
 */
/** Resolves a reply's inline image (cas-85bfb) through the publishing machine's media ticket, or with `page` an HTML file card through its page ticket (GH #2987). */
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
  /** Supervisor codename; bold in the thread header and the accessible label. */
  supervisor: string;
  /** Machine label and project name for the mono line beneath the name. */
  machine?: string;
  project?: string;
  /** The session's reported harness: the empty card wears its mark, as the header does (cas-36cb). */
  harness?: () => string | undefined;
  /** True while the supervisor is executing: paints the working line. */
  working?: () => boolean;
  /** The pairing link the operator made from Commander for this conversation (cas-b5c8), if any. */
  pairing?: () => PairingCard | undefined;
  pairingHandlers?: PairingCardHandlers;
  /** Daemon-owned phase facts; a clock here only changes their display. */
  phase?: () => PhaseLine | undefined;
  /**
   * Render the thread's own header. Inside the conversation shell the shell
   * supplies the single Pebble header (conversationHeaderMarkup), so main.ts
   * and the fixture pass false; a standalone mount keeps the default.
   */
  header?: boolean;
  /**
   * The last thing said in this conversation, echoed faintly under the
   * nothing-waiting line when the thread has no turns to show (Pebble 4).
   */
  echo?: () => string | undefined;
  /**
   * Refused sends offer to put their text back into the composer. The send is
   * passed too, so the caller can retire it once the edited version goes out.
   */
  editMessage?: (text: string, send: ConversationSend) => void;
  /** Refused sends offer to go out again unchanged (same text, same in_reply_to). */
  retryMessage?: (send: ConversationSend) => void;
  cancelMessage?: (send: ConversationSend) => void;
  /**
   * A send refused because this device does not control the session offers
   * Take control on the message itself, beside Retry (cas-3433): the refusal
   * tells the operator to take control, so the control sits where they read it.
   */
  takeControl?: (send: ConversationSend) => void;
  /**
   * Whether this device controls the session now. Once it does, a control
   * refusal stops offering Take control and says Retry will go through
   * (cas-8e0a); if control is lost again, both come back.
   */
  controlHeld?: () => boolean;
  /**
   * Whether the conversation's session is live now (cas-d15c). A send that
   * expired waiting for it then says Retry will go through, instead of
   * "once the session is live again" under a header that reads Live.
   */
  sessionLive?: () => boolean;
  commandReceipts?: () => readonly CommandReceipt[];
  commandStep?: (clientRef: string, key: CommandKey) => void;
  commandDismiss?: (clientRef: string) => void;
  /**
   * The device holding control when this one cannot take it over. A control
   * refusal then names it and says to take control once it is released, as
   * the composer does (cas-1730, cas-008f N01). Take control stays on the
   * message so the reader keeps their place (cas-008f).
   */
  controlHolder?: () => string | undefined;
  /**
   * Quick replies and composer replies to an ask go through this; the caller
   * sends with in_reply_to = the ask's notification_id and records the send
   * in the history with the same replyTo, which is what marks the ask answered.
   */
  respond?: (ask: OperatorReply, text: string) => void | Promise<void>;
  /** Current task snapshot for inline task links, scoped to this conversation. */
  tasks?: () => readonly ProgressTask[];
  openTask?: (id: string) => void;
  /**
   * A secret request's Save securely / Decline (cas-1996). The caller POSTs
   * to the hub's secrets route; the value never enters a send, the journal
   * or the history.
   */
  answerSecret?: SecretAnswerer;
  /**
   * What the session is doing while it has said nothing to Commander
   * (cas-55a4): when it last did anything and between whom. The empty
   * thread shows it, so a live session never reads as idle or as a copy.
   */
  activity?: () => { at?: number; label?: string; terminal?: boolean } | undefined;
  /**
   * The conversation header's connection label ("Live", "Degraded",
   * "Reconnecting", "Needs pairing", …). The empty thread reads it, so it
   * never promises new messages over a connection that cannot carry them
   * (cas-010f). Unset reads as live.
   */
  connection?: () => string | undefined;
  /** Requests the next older durable page when history has more turns. */
  loadEarlier?: (source?: "scroll") => void;
  /** Whether the daemon reported an older page still available. */
  hasEarlier?: () => boolean;
  /** Keeps the paging control honest while a request is in flight. */
  loadingEarlier?: () => boolean;
  /**
   * The first history page is on its way: an empty thread shows a loading
   * line rather than claiming nothing is waiting (cas-04ee).
   */
  loadingHistory?: () => boolean;
  historyError?: () => { detail: string; before?: number } | undefined;
  retryHistory?: () => void;
  /**
   * When this conversation began to open (cas-813a). The loading line keeps
   * the attach's motion clock, so it doesn't start its motion over.
   */
  openingSince?: () => number | undefined;
  /** The loaded page reaches the beginning of the project history. */
  historyEnd?: () => boolean;
  /**
   * The operator dismissed or restored a failed send, or dismissed a question
   * (cas-16eed). The caller refreshes what reads the history beside the thread
   * (the list preview, the composer's pointer at the refused message) and
   * keeps the dismissed questions across a reload.
   */
  dismissalsChanged?: () => void;
  /**
   * Show work (cas-ff22): the session's work events, oldest first, or
   * undefined while Show work is off. Off, the thread is the conversation's
   * alone.
   */
  work?: () => readonly WorkEvent[] | undefined;
  /** Detail and disclosure state for work rows; required with `work`. */
  workRows?: WorkRowsContext;
}

const TICK = '<svg class="tick" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.6 8.6l3.3 3.3L13.4 4.4"/></svg>';
/** Warning triangle for a refused send; decorative — the "Not sent" text carries the meaning. */
const CLOSE = '<svg class="close" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8"/></svg>';
const CHEVRON_UP = '<svg class="chevron" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 10l4-4 4 4"/></svg>';

/**
 * The line the collapsed question bar shows (cas-16eed): the question itself
 * when the message has one ("open the PR to main and cut a release?" out of
 * "- **Ask:** open the PR…"), else its first line. Markdown marks and a
 * leading "Ask:" / "Question:" label are dropped; the bar ellipsises.
 */
export function askLine(message: string): string {
  const lines = message.split(/\r?\n/).map((line) => plainTextMarkdown(line)
    .replace(/^\s*(?:[-*•+]|\d+[.)])\s+/, "")
    .replace(/^\s*(?:ask|question|decision needed|decision)\s*:\s*/i, "")
    .trim()).filter(Boolean);
  const question = [...lines].reverse().find((line) => line.endsWith("?"));
  return question ?? lines[0] ?? "";
}

/**
 * The block in a rendered ask that carries its question (the line `askLine`
 * names), innermost and last when several match.
 */
export function askLineElement(body: HTMLElement, message: string): HTMLElement | undefined {
  const question = askLine(message);
  if (!question) return undefined;
  const blocks = [...body.querySelectorAll<HTMLElement>("p, li, h1, h2, h3, h4, h5, h6, blockquote")];
  return blocks.reverse().find((block) => askLine(block.textContent ?? "") === question);
}

/**
 * cas-8674 (journey F6): an opened pinned card's body scrolls inside a
 * quarter of the screen, and a question usually ends its message, under the
 * preamble. Scroll the body (only the body, never the page) so the question
 * sits in view beside its choices; one taller than the body shows its start.
 */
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

/**
 * Give focus back inside a rebuilt bubble (cas-8e0a F01). The same control
 * keeps it when it survived the rebuild. Otherwise Retry takes it (after
 * Take control, Retry is the next step), then any action, then the message
 * itself. Never the page body.
 */
function landFocusIn(bubble: HTMLElement, className: string): void {
  const same = className ? [...bubble.querySelectorAll<HTMLElement>("button")].find((button) => button.className === className) : undefined;
  const target = same ?? bubble.querySelector<HTMLElement>(".conversation-retry") ?? bubble.querySelector<HTMLElement>("button");
  if (target) { target.focus({ preventScroll: true }); return; }
  bubble.tabIndex = -1;
  bubble.focus({ preventScroll: true });
}

/** The header's connection label, as the empty thread reads it. */
function connectionKind(label: string | undefined): "live" | "degraded" | "pairing" | "blocked" | "unsupported" | "reconnecting" | "unreachable" {
  return label === undefined || label === "Live" ? "live"
    // cas-d043 G04: the browser's cause, not the machine's.
    : label === BROWSER_BLOCKED ? "blocked"
      : label === BROWSER_UNSUPPORTED ? "unsupported"
    // cas-97d58 F10: the half-open header's "Unsteady" is the banner's
    // "unsteady — checking…", not "can't be reached".
    : label === "Degraded" || label === UNSTEADY ? "degraded"
      : label === NEEDS_PAIRING ? "pairing"
        : label === "Reconnecting" || label === "Connecting" || label === "Idle" || label === CANT_REACH_RETRYING ? "reconnecting"
          : "unreachable";
}

/**
 * What the empty thread says (cas-010f), from the header's connection label
 * and whether this session's first history page has resolved:
 * - `loading`: the page is on its way over a connection that can bring it;
 * - `waiting`: it cannot arrive until the connection is back, so the card
 *   says why instead of claiming there is nothing;
 * - `empty`: the page resolved with no turns of this session's own.
 * Plain words only: no product codename, and the generated session codename
 * stays in the card's meta line.
 */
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

/**
 * The empty thread's activity line (cas-010f): plain words, no queue jargon.
 * The supervisor's terminal output when that is newest; otherwise the
 * session's own last activity.
 */
export function emptyCardActivityText(activity: { at?: number; terminal?: boolean }, now: number): string {
  if (activity.at === undefined) return "";
  return `${activity.terminal ? "Terminal output" : "Last active"} ${relativeAgo(activity.at, now)}`;
}

/** "Last activity 3m ago · supervisor → worker-1": a conversation row's title (cas-55a4). */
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

/** Name the question an answer belongs to; unavailable history stays explicit. */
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

/** "Earlier session calm-puma-34, Yesterday" (cas-55a4). */
export function earlierSessionLabel(entry: Pick<EarlierSession, "session" | "lastAt">, now: number): string {
  const when = entry.lastAt === undefined ? undefined : dayLabel(entry.lastAt, now);
  if (!entry.session) return `Earlier messages with no session recorded${when ? `, ${when}` : ""}`;
  return `Earlier session ${sessionCodename(entry.session)}${when ? `, ${when}` : ""}`;
}

/** One collapsed earlier session: its label, then its turns with their day and time. */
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
      // cas-8d52: an earlier session's supervisor by its own codename.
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

/**
 * The dismissed-messages chip's words (cas-6a96, journey F36). It counts the
 * messages the operator dismissed, so it says "dismissed": a thread notice
 * beside it counts the not-confirmed messages still in the thread, and the
 * two used to read as contradicting counts of the same thing ("2 messages
 * not confirmed" over "Show 3 messages not confirmed"). Messages known not to
 * have gone keep their plain "unsent" name.
 */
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
  /**
   * A compact bookmark above the composer points to the complete question
   * in the flow. It hides when no ask is waiting and clears on answer.
   */
  readonly pinned: HTMLElement;
  private readonly head: HTMLElement;
  private readonly loadEarlier: HTMLButtonElement;
  private readonly msgs: HTMLElement;
  private readonly endReceipt: HTMLElement;
  private readonly commands: HTMLElement;
  private commandSignature = "";
  private readonly empty: HTMLElement;
  /** Other sessions' turns, collapsed and labelled (cas-55a4); never part of the log. */
  private readonly earlier: HTMLElement;
  /**
   * "Jump to latest", shown while the reader is scrolled away from the tail.
   * Mount it above the composer (as main.ts does), outside the scrolling
   * thread, so it takes its own row instead of floating over a turn (cas-97ea).
   */
  readonly jump: HTMLButtonElement;
  /**
   * "1 unsent message": shown while failed sends are dismissed (cas-16eed).
   * Mount it above the composer beside Jump to latest; pressing it brings
   * them back with their Edit and Retry.
   */
  readonly unsent: HTMLButtonElement;
  private readonly options: ConversationViewOptions;
  /** Composer focus/keyboard state, used to keep the thread tail visible. */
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
  /** Coalesced status lines the operator opened with "Show full update"; survives repaints. */
  private expanded = new Set<string>();
  /**
   * cas-b00c: messages in the unconfirmed runs the operator opened with
   * Review (cas-ca7f): a run is open while any of its messages is here, so a
   * later, separate run starts as one notice instead of opening already
   * expanded, and dismissing one message keeps the rest of its run open.
   */
  private readonly reviewedRuns = new Set<string>();
  private readonly pendingReplyLinks = new Set<number>();
  private unconfirmedByKey = new Map<string, UnconfirmedRun>();
  private following = true;
  /**
   * Where the reader was, by turn, while not following the tail (cas-2093).
   * A reconnect rebuilds the pane card around this view, and the browser
   * resets the moved thread's scroll to the top; this puts the reader back.
   */
  private place?: { key: string; offset: number };
  private placePending = false;
  /** The scroll position this view last saw or set; another value means the browser reset it. */
  private scrolledTo = 0;
  /**
   * cas-71af (1584 QA F01): Load earlier held focus when pressed. It is
   * disabled while the page loads and hidden once the last page lands, and
   * either used to drop focus to the page body.
   */
  private loadEarlierFocus = false;
  /**
   * cas-c2cb: a control in the thread the reader moved focus to. Their focus
   * scrolled it into view, so it outranks a pending put-back of the reading
   * position (placePending), which would scroll it back out of the thread.
   * The same control given focus back after a rebuild (recovery) is not a move,
   * and neither is focus this view places itself.
   */
  private focusMoved?: HTMLElement;
  /** The control in the thread that last held focus, kept across a re-mount's drop to <body>. */
  private focusedControl?: HTMLElement;
  /** Set while this view places focus itself (Load earlier's own recovery). */
  private placingFocus = false;
  private pinPending = false;
  /**
   * cas-100f: a render found the thread somewhere it did not see or set while
   * following its tail, and the pin back waits for the next frame. That
   * frame's scroll steps run first: a pending scroll event (the reader's)
   * claims it, while a re-mount's reset (no event) is pinned before paint.
   */
  private pinDeferred = false;
  /** The thread's height at the last scroll or resize it saw (cas-16eed). */
  private lastHeight?: number;
  /** The thread's content height at the last scroll it saw (cas-acb4b). */
  private lastContentHeight?: number;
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
    // The keyed reading anchor owns compensation, including spacer changes.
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
    // Asking for older turns is reading, not following the tail: the page
    // lands above and the turn on screen stays put (journey F7).
    this.loadEarlier.onclick = () => {
      this.following = false;
      // Paging holds the reader's turn from here (journey F7), not the button.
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
      // A scrollbar drag is reading intent too. Clicks on thread content
      // keep following; only the scrollbar gutter belongs to this control.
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
      const layoutChanged = (this.lastHeight !== undefined && height !== this.lastHeight)
        || (this.lastContentHeight !== undefined && contentHeight !== this.lastContentHeight);
      const scrollingUp = scrollTop < this.scrolledTo;
      const readerLeftTail = scrollTop < this.scrolledTo - 1 && !shouldFollowTail(this.element)
        && (!this.following || !layoutChanged);
      if (readerLeftTail) {
        this.following = false;
        // cas-239c: Jump to latest takes its row from the thread's height. After
        // a short scroll up from the tail, keep what sat on the bottom edge (a
        // table's Copy row) in view instead of sliding it under that row.
        const anchorBottom = this.jump.hidden && scrollTop > 0 && this.scrolledTo - scrollTop < height;
        this.jump.hidden = false;
        if (anchorBottom) this.element.scrollTop = scrollTop + height - this.element.clientHeight;
        this.lastHeight = this.element.clientHeight;
        this.lastContentHeight = this.element.scrollHeight;
        this.scrolledTo = this.element.scrollTop;
        if (this.focusMoved && !this.shows(this.focusMoved)) this.focusMoved = undefined;
        this.notePlace();
        this.scrollWindow(true);
        return;
      }
      if (this.pinPending) return;
      // cas-16eed: the phone keyboard shrinks the thread, and the browser's
      // own scroll adjustment for that lands here before the resize observer
      // does. A scroll that comes with a height change is layout, not the
      // reader scrolling away: a thread following its tail keeps following.
      if (this.lastHeight !== undefined && height !== this.lastHeight) {
        this.lastHeight = height;
        if (this.following) { this.pin(); return; }
      }
      this.lastHeight = height;
      // A scroll that comes with a change of content height while following
      // is layout (content grew, the browser re-anchored), not the reader.
      const grew = this.lastContentHeight !== undefined && contentHeight !== this.lastContentHeight;
      this.lastContentHeight = contentHeight;
      if (grew && this.following) { this.pin(); return; }
      this.following = !this.focusHeld() && shouldFollowTail(this.element);
      this.jump.hidden = this.following;
      this.scrolledTo = this.element.scrollTop;
      // The reader scrolled their focused control away: their scroll is the place now.
      if (this.focusMoved && !this.shows(this.focusMoved)) this.focusMoved = undefined;
      this.notePlace();
      this.scrollWindow(scrollingUp);
    }, { passive: true });
    this.element.addEventListener("focusin", (event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement) || target === this.element) return;
      if (target !== this.focusedControl && !this.placingFocus) {
        this.focusMoved = target;
        // The reader moved to a control the thread does not show, or one a
        // thread following its tail would pin out of view (Load earlier, above,
        // just after a reconnect reset the scroll to the top). The browser
        // shows it; pinning to the tail, or putting a reconnect's reading
        // position back, would scroll it straight out again. The reader's
        // focus is the place now.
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
      // No next target: a re-mount dropped it, and recovery gives the same control focus back.
      if (!(next instanceof Node) || this.element.contains(next)) return;
      this.focusedControl = undefined;
      this.focusMoved = undefined;
    });
    if (typeof ResizeObserver !== "undefined") {
      this.resize = new ResizeObserver(() => {
        for (const node of this.msgs.querySelectorAll<HTMLElement>(".coalesce-turn")) syncClampPill(node);
        this.syncReplyFolds();
        this.lastHeight = this.element.clientHeight;
        this.fitEmptyMeta();
        this.noticeReset();
        this.restorePlace();
        if (this.following) this.pin();
      });
      this.resize.observe(this.element);
      // cas-acb4b: the thread's content grows after it was pinned (file cards
      // and late text layout finish after the first paint) while the scroll
      // box keeps its size. Watching only the box left a thread that was
      // following its tail a few exchanges above it, and the browser's next
      // scroll-anchoring nudge then read as the reader scrolling away.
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

  /** Mount and session-state callbacks share one presentation before paint.
   * Keeping layout out of the row's click lets its shell finish before the
   * thread measures it; an intervening immediate update satisfies the request.
   */
  requestUpdate(): void {
    if (this.disposed || this.updateRequest) return;
    const request = this.updateRequest = {};
    requestAnimationFrame(() => {
      if (!this.disposed && this.updateRequest === request) this.update();
    });
  }

  /** Re-derive the thread from the history; nodes are keyed so grouping survives. */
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

  /** Scroll-only window changes reuse the last data/state presentation. */
  private render(reuseModel: boolean): void {
    if (this.disposed) return;
    if (this.updateRequest) reuseModel = false;
    this.updateRequest = undefined;
    this.noticeReset();
    this.restorePlace();
    // Turns added above the reader (Load earlier) must not move what they are
    // reading (journey F7): remember the first turn on screen and where it sat.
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
    // A dismissed failed send leaves the thread (cas-16eed); the unsent chip brings it back.
    const work = this.options.work?.();
    if (!reuseModel || !this.model) {
      const events = this.history.visibleEvents();
      const replies = events.filter(event => event.kind === "reply");
      // A progress note never takes the final answer's place.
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
      // A visual chunk boundary must not split a logical unconfirmed run.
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
    // The first history page changes the observed message box from empty to
    // populated. In a browser its resize callback can fold and pin before
    // paint, after natural layout, without measuring each intermediate write.
    const firstPageLayout = this.resize !== undefined && this.following
      && this.nodes.size === 0 && (this.msgs.hidden || this.lastHeight === undefined)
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
    // Only re-append when the sequence changed: an unchanged list keeps its
    // scroll position and selection.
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
    // An older-page failure belongs beside the paging control the reader
    // used, not beyond the cached tail of a long conversation.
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
      // The button sits above every turn, so the browser's own scroll
      // anchoring has nothing to hold on to; hold the turn ourselves.
      const drift = held.getBoundingClientRect().top - anchor.top;
      if (Math.abs(drift) > 0.5) this.element.scrollTop += drift;
      // cas-2093 (F12): the last page landed. The end of history is stated on
      // screen, not left above the fold.
      if (offeredEarlier && !hasEarlier) this.revealHistoryEnd();
    }
    this.restorePlace();
    // An unseen move still awaits its scroll event (or a remount's deferred
    // pin). Keep the observed baseline so that event can stop a pending pin
    // when the reader has scrolled up to Load earlier.
    if (!this.pinDeferred) this.scrolledTo = this.element.scrollTop;
    this.lastContentHeight = this.element.scrollHeight;
    this.notePlace();
    if (this.following && document.getSelection()?.isCollapsed !== false) this.pinUnlessUnseen();
    if (this.loadEarlierFocus && !loadingEarlier) this.restoreLoadEarlierFocus(document);
    if (revealHistoryFailure) {
      // An older-page error is now the reader's place. A queued activity pin
      // or reconnect restoration must not take its Retry control back offscreen.
      if (historyError?.before !== undefined) {
        this.following = false;
        this.pinDeferred = false;
        this.placePending = false;
        this.place = undefined;
      }
      this.historyFailure.scrollIntoView?.({ block: "nearest" });
      this.scrolledTo = this.element.scrollTop;
      this.notePlace();
      this.jump.hidden = shouldFollowTail(this.element);
    }
  }

  /** Explicit paging through rows already held in memory. */
  private moveWindow(earlier: boolean): void {
    // A paging button moves to the newly exposed cached rows. Holding the old
    // turn here would send the next scroll frame straight back to that window.
    this.following = false;
    this.earlierIntent = false;
    this.place = undefined;
    this.placePending = false;
    this.scrolledTo = this.element.scrollTop;
    if (earlier) this.window.earlier(); else this.window.later();
    this.update();
    const first = [...this.msgs.children].find(node => node !== this.above && node !== this.below) as HTMLElement | undefined;
    if (first) this.element.scrollTop += first.getBoundingClientRect().top - this.element.getBoundingClientRect().top;
    this.scrolledTo = this.element.scrollTop;
    this.notePlace();
  }

  /** Claim an upward reading gesture before the browser delivers its scroll. */
  private noteEarlierIntent(up: boolean): void {
    this.earlierIntent = up;
    // Claim the reader's place before a pending pin or resize callback can
    // run, even when the browser has not delivered their scroll event yet.
    if (up && this.element.scrollTop > 0) this.following = false;
  }

  /** Scroll intent, rather than mount/resize, is the only automatic paging trigger. */
  private scrollWindow(up: boolean): void {
    // A tail/layout scroll may already own this frame when the reader wheels
    // upward. Coalesce their direction too, rather than dropping the gesture.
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
        // Only entering an unmounted range requires layout and reconciliation.
        // Two edge reads replace measuring/rebuilding the whole thread per frame.
        const rows = [...this.nodes.values()];
        const first = rows[0]?.getBoundingClientRect();
        const last = rows.at(-1)?.getBoundingClientRect();
        const bounds = this.element.getBoundingClientRect();
        if ((this.window.hasEarlier && first && first.top >= bounds.top)
          || (this.window.hasLater && last && last.bottom <= bounds.bottom)) this.render(true);
      }
    });
  }

  /**
   * Once the page it asked for lands, Load earlier gets its focus back; after
   * the last page, where it hides, focus goes to the "No earlier history"
   * line (else the oldest turn) at the top, where the button was. A reader
   * who moved focus elsewhere meanwhile keeps it there.
   */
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

  /** Focus this view places itself, without scrolling: not the reader moving it (cas-c2cb). */
  private placeFocus(target: HTMLElement): void {
    this.placingFocus = true;
    try { target.focus({ preventScroll: true }); } finally { this.placingFocus = false; }
  }

  /** Whether the element sits wholly above the thread's last screenful, where following the tail cannot show it. */
  private hiddenAtTail(element: HTMLElement): boolean {
    const view = this.element.getBoundingClientRect();
    const bottom = element.getBoundingClientRect().bottom - view.top + this.element.scrollTop;
    return bottom <= this.element.scrollHeight - this.element.clientHeight;
  }

  /** Whether any of the element shows inside the thread's scroll box. */
  private shows(element: HTMLElement): boolean {
    const view = this.element.getBoundingClientRect();
    const box = element.getBoundingClientRect();
    return box.height > 0 && box.bottom > view.top && box.top < view.bottom;
  }

  /**
   * The control the reader moved focus to, while it still has focus (cas-c2cb).
   * A re-mount drops focus to <body> for a moment before recovery gives it
   * back, so that does not count as the reader moving on.
   */
  private focusHeld(): HTMLElement | undefined {
    const target = this.focusMoved;
    const active = target?.ownerDocument.activeElement;
    if (target && target.isConnected && this.element.contains(target)
      && (active === target || !active || active === target.ownerDocument.body)) return target;
    this.focusMoved = undefined;
    return undefined;
  }

  /**
   * The first turn still on screen (by its key), and its top edge, before a
   * repaint. Keyed bubbles, not top-level items: an older page's turns from
   * the same sender join the reader's group, which is rebuilt, and an older
   * page from the same day slots in under the day line, which stays put.
   */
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

  /**
   * The last page the reader asked for is above them; they asked for it to
   * read it. Scroll up just enough that its first line, the end of history,
   * is at the top: the page reads down to where they were.
   */
  private revealHistoryEnd(): void {
    const end = this.msgs.querySelector<HTMLElement>(":scope > .history-end");
    if (!end) return;
    const view = this.element.getBoundingClientRect();
    const above = view.top - end.getBoundingClientRect().top;
    if (above <= 0) return;
    this.element.scrollTop -= above;
  }

  /** Remember the reader's turn and its offset from the top of the thread (cas-2093). */
  private notePlace(): void {
    if (this.following) { this.place = undefined; return; }
    if (!this.element.isConnected || this.element.clientHeight === 0 || this.placePending) return;
    const anchor = this.readingAnchor();
    if (anchor?.key === undefined) return;
    this.place = { key: anchor.key, offset: anchor.top - this.element.getBoundingClientRect().top };
  }

  /**
   * A thread taken out of the page and put back (a reconnect rebuilds the
   * pane card around it) comes back scrolled to its top, with no scroll event
   * to say so. A position this view did not see or set is that reset: put the
   * reader back (cas-2093).
   */
  private noticeReset(): void {
    if (!this.element.isConnected || this.element.clientHeight === 0) return;
    if (Math.abs(this.element.scrollTop - this.scrolledTo) > 1) {
      // cas-682f: a reset puts the thread at its top. Elsewhere, a reader who
      // is not following moved it (scrollIntoView) and its scroll event is
      // still queued; that scroll is their place, not drift to undo.
      if (this.following || this.element.scrollTop <= 1) this.placePending = true;
      return;
    }
    // An outage banner can add padding above the turns without changing
    // scrollTop. The remembered turn, rather than the offset alone, reveals
    // that layout drift before this update captures a new reading anchor.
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
    // Not drawn yet: try again on the next update.
    if (!node) return;
    this.placePending = false;
    // cas-c2cb: the reader tabbed to a control here after the reset, and their
    // focus scrolled it into view. If putting the old position back would
    // scroll that control out of the thread, their focus is the place now.
    const focused = this.focusHeld();
    const before = this.element.scrollTop;
    const shownBefore = focused !== undefined && this.shows(focused);
    const offset = node.getBoundingClientRect().top - this.element.getBoundingClientRect().top;
    this.element.scrollTop += offset - place.offset;
    if (focused && shownBefore && !this.shows(focused)) {
      this.element.scrollTop = before;
      this.scrolledTo = before;
      this.notePlace();
    }
  }

  private anchorNode(anchor: { key?: string; node: HTMLElement }): HTMLElement | undefined {
    if (anchor.key !== undefined) {
      for (const node of this.msgs.querySelectorAll<HTMLElement>("[data-key]")) if (node.dataset.key === anchor.key) return node;
    }
    return anchor.node.isConnected ? anchor.node : undefined;
  }

  /**
   * While an older page loads the button stays readable (it is the only
   * loading signal): ink-mid at full opacity, the thread's three-dot working
   * mark beside the label, and aria-busy on the thread for assistive tech.
   */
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

  /**
   * The most recent unanswered ask, bookmarked above the composer; answering,
   * dismissing or retiring it unpins it (cas-16eed). Collapsed, it is a
   * one-line bar naming the question; expanded, the whole card with its
   * choices. Either way it offers Dismiss, and on a touch screen it swipes off.
   */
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
      // Only the latest ask owns the shared composer's reply target.
      if (!(ask.options ?? []).some(option => option.trim())) document.getElementById("message-text")?.focus({ preventScroll: true });
    };
    const dismiss = document.createElement("button"); dismiss.type = "button"; dismiss.className = "pinned-dismiss";
    dismiss.setAttribute("aria-label", "Dismiss question"); dismiss.title = "Dismiss question"; dismiss.innerHTML = CLOSE;
    dismiss.onclick = () => this.dismissAsk(ask.notification_id, true);
    bar.append(jump, dismiss); this.pinned.replaceChildren(bar); this.pinned.hidden = false;
    if (focused) [...this.pinned.querySelectorAll<HTMLElement>("button")].find(button => button.className === focused)?.focus({ preventScroll: true });
  }

  /**
   * The operator is writing (the composer has focus on a small or touch
   * screen, or the phone keyboard is up): the pinned question folds to its
   * bar so the latest conversation stays readable above the field
   * (cas-16eed). Starting to compose again folds a question the operator had
   * opened; their own collapse stays.
   */
  setComposing(composing: boolean): void {
    if (this.disposed || this.composing === composing) return;
    this.composing = composing;
    this.renderPinned(this.element.ownerDocument);
    if (this.following) this.pin();
  }

  /**
   * cas-1996: once the hub saved or declined a secret, it stops waiting here
   * at once, before the hub's reply reaches the history. The repaint waits a
   * task so the card first records its outcome.
   */
  private async answerSecret(request: OperatorReply, answer: Parameters<SecretAnswerer>[1]): ReturnType<SecretAnswerer> {
    const outcome = await this.options.answerSecret!(request, answer);
    setTimeout(() => {
      if (this.disposed || !this.history.dismissAsk(request.notification_id)) return;
      this.update();
      this.options.dismissalsChanged?.();
    }, 0);
    return outcome;
  }

  /** Dismiss a waiting ask: it unpins, stops waiting, and its copy in the thread keeps its choices. */
  private dismissAsk(id: number, byKeyboard: boolean): void {
    if (!this.history.dismissAsk(id)) return;
    this.update();
    this.options.dismissalsChanged?.();
    // The control that had focus is gone; the composer is where the operator goes next.
    if (byKeyboard) this.element.ownerDocument.querySelector<HTMLElement>("#message-text")?.focus({ preventScroll: true });
  }

  /** Dismiss a failed send out of the thread; the unsent chip keeps a way back. */
  private dismissSend(send: ConversationSend, bubble: HTMLElement): void {
    const hadFocus = bubble.contains(this.element.ownerDocument.activeElement);
    if (!this.history.dismissSend(send.id)) return;
    this.update();
    this.options.dismissalsChanged?.();
    if (hadFocus && !this.unsent.hidden) this.unsent.focus({ preventScroll: true });
  }

  /** Bring the dismissed failed sends back, and land on the first one's Retry. */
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
    // cas-b00c (journey F19): a message whose delivery was not confirmed may
    // well have arrived, so the chip does not call it unsent.
    const unconfirmed = dismissed.filter((send) => send.state === "unconfirmed").length;
    const signature = `${count}:${unconfirmed}`;
    if (this.unsent.dataset.count === signature) return;
    this.unsent.dataset.count = signature;
    // cas-ca7f (cas-b00c QA F02): the chip's tone is decided, not inherited.
    // Only messages that may well have arrived (not confirmed) take the
    // caution tone the thread gives them; any message known not to be sent
    // keeps the critical tone, because that one certainly needs the operator.
    this.unsent.dataset.tone = unconfirmed === count ? "caution" : "critical";
    const copy = unsentChipCopy(count, unconfirmed);
    const document = this.element.ownerDocument;
    const glyph = document.createElement("template"); glyph.innerHTML = WARN;
    const text = document.createElement("span"); text.textContent = copy.text;
    const action = document.createElement("span"); action.className = "conversation-unsent-show"; action.setAttribute("aria-hidden", "true"); action.textContent = "Show";
    this.unsent.replaceChildren(glyph.content.firstElementChild!, text, action);
    this.unsent.setAttribute("aria-label", copy.label);
  }

  /**
   * Who said a turn (cas-8d52, journey F13): a turn from another session
   * than the one the thread is attached to is that session's, by its own
   * codename, never the current supervisor's.
   */
  private speakerOf(session: string | undefined): string {
    return session && this.history.currentSession !== undefined && session !== this.history.currentSession ? sessionCodename(session) : this.options.supervisor;
  }

  /**
   * cas-d8a5 (journey F32): a group is spoken as "cas-src supervisor", with
   * the codename (or its earlier session) as the description.
   */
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

  /** An ask or blocker repaints when the operator answers it, not only when its own event changes. */
  private turnSignature(turn: ThreadTurn): string {
    const reply = turn.event.kind === "reply" ? turn.event.value : undefined;
    const answered = reply?.kind === "ask" || reply?.kind === "secret" ? this.history.answered(reply.notification_id) : undefined;
    const waiting = reply?.kind === "blocker" ? this.history.waiting().some((item) => item.notification_id === reply.notification_id) : undefined;
    // The bookmark target changes when the newest waiting question changes.
    const pinned = reply?.kind === "ask" ? this.history.pinnedAsk()?.notification_id === reply.notification_id : undefined;
    // A question that stops waiting (dismissed, or its session ended) repaints quiet (cas-16eed).
    const retired = reply?.kind === "ask" || reply?.kind === "blocker" || reply?.kind === "secret" ? this.history.retirement(reply.notification_id) : undefined;
    const delivered = turn.event.kind === "send" ? this.history.showsDeliveryStatus(turn.event.value) : undefined;
    // A refused send repaints when control changes hands (cas-8e0a).
    const held = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.controlHeld?.() === true : undefined;
    const holder = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.controlHolder?.() : undefined;
    // ...and when its session comes back (cas-d15c).
    const live = turn.event.kind === "send" && turn.event.value.state === "error" ? this.options.sessionLive?.() === true : undefined;
    // An unconfirmed send settles once the supervisor speaks after it (journey F10).
    const settled = turn.event.kind === "send" && turn.event.value.state === "unconfirmed" ? this.history.repliedSince(turn.event.value) : undefined;
    // cas-b00c: a run of unconfirmed messages repaints when Review opens or closes it.
    const review = settled === false ? [...this.reviewedRuns].join(",") : undefined;
    const earlierQuestion = reply?.reply_to_session ? this.earlierQuestion(reply) : undefined;
    // cas-97d58 F18: a live send repaints when its confirmation cue is due.
    const confirming = turn.event.kind === "send" && turn.event.value.state === "sending" ? this.history.awaitsConfirmation(turn.event.value) : undefined;
    return JSON.stringify([turn.event, earlierQuestion, answered && [answered.id, answered.state, answered.text], waiting, pinned, retired, delivered, held, holder, settled, live, review, confirming]);
  }

  /** What a reply's chips and task tags show; a change here updates them where they are. */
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

  /**
   * Nothing waiting (empty.html): the machine's monogram in the theme's action colour, the
   * project (then machine · codename), a quiet centred line, and the last message as a faint
   * echo. Lives beside `.msgs`, never inside it, so the log stays a log.
   */
  private renderEmpty(show: boolean, loading = false): void {
    this.empty.hidden = !show;
    this.msgs.hidden = show;
    if (!show) { this.empty.replaceChildren(); delete this.empty.dataset.signature; delete this.empty.dataset.state; return; }
    const { supervisor, machine, project } = this.options;
    // cas-010f: "no messages" only once this session's first page resolved
    // empty, and in words that match the header's connection state.
    const copy = emptyThreadCopy({ project, machine, connection: this.options.connection?.(), resolved: !loading });
    if (copy.state === "loading") {
      // Until the first page lands, "Nothing waiting" would be a guess.
      if (this.empty.dataset.state === "loading") return;
      this.empty.dataset.state = "loading";
      delete this.empty.dataset.signature;
      // cas-813a: the same line the attach showed, in the same place, with
      // its motion clock counted from when the conversation began to open.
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
    // The project titles the card, as it titles the header and every list row
    // (journey F7); machine and codename sit beneath it. Without a project the
    // codename is the only name there is, and it keeps the title.
    const name = document.createElement("b"); name.textContent = project || supervisor; name.title = project || supervisor;
    if (!project) name.className = "codename";
    const where = document.createElement("span"); where.className = "proj2"; where.dataset.testid = "proj2";
    where.title = [machine, project ? supervisor : undefined].filter(Boolean).join(" · ");
    // cas-766c: as in the header, the machine name holds its place; its OS
    // word goes first, then the codename yields (fitMachineLine).
    const host = document.createElement("span"); host.className = "proj2-machine"; host.innerHTML = hostMarkup(machine ?? "");
    if (machine) where.append(host);
    if (project) {
      const secondary = document.createElement("span"); secondary.className = "codename"; secondary.dataset.testid = "codename"; secondary.textContent = supervisor;
      const separator = document.createElement("span"); separator.className = "proj2-sep"; separator.textContent = " · ";
      where.append(...(machine ? [separator] : []), secondary);
    }
    // cas-55a4: an honest empty state. This session has said nothing here
    // yet; another session's thread is never shown in its place. The sentence
    // names the role (journey F13); the codename is in the line above it.
    const said = document.createElement("p"); said.className = "said"; said.setAttribute("role", "status");
    said.textContent = copy.said;
    const children: HTMLElement[] = [mono, name, where, said];
    if (activityText) {
      // One quiet line: when the session last did anything (cas-010f).
      const foot = document.createElement("p"); foot.className = "empty-foot";
      const live = document.createElement("span"); live.className = "empty-activity"; live.dataset.testid = "empty-activity"; live.textContent = activityText; foot.append(live);
      children.push(foot);
    }
    if (echo) { const quiet = document.createElement("div"); quiet.className = "quiet"; quiet.textContent = echo; children.push(quiet); }
    this.empty.replaceChildren(...children);
    if (typeof requestAnimationFrame !== "undefined") requestAnimationFrame(() => this.fitEmptyMeta());
  }

  /**
   * Other sessions' Commander turns (cas-55a4): one collapsed, labelled
   * section per session, "Earlier session calm-puma-34, Yesterday". They are
   * read-only history: nothing in them waits, pins or answers. Above the
   * thread when it has turns; under the empty card when it has none, so the
   * card says first that this session has not written yet.
   */
  private renderEarlier(threadEmpty: boolean): void {
    const sessions = this.history.earlierSessions();
    this.earlier.hidden = sessions.length === 0;
    // Jump to latest is mounted outside the thread, so place by the card and the button.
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

  /** The empty card's machine · codename line, fitted like the header's (cas-71af). */
  private fitEmptyMeta(): void {
    const line = this.empty.querySelector<HTMLElement>(":scope > .proj2");
    if (!line || this.empty.hidden) return;
    const style = getComputedStyle(this.empty);
    fitMachineLine(line, this.empty.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight));
  }

  /** "the cas-src supervisor", never the generated codename (cas-71f4, journey F20). */
  private supervisorPhrase(): string {
    return this.options.project ? `the ${this.options.project} supervisor` : "the supervisor";
  }

  /** Cheap liveness poll: repaints only when the working state actually flipped. */
  refreshWorking(): void {
    if (this.disposed) return;
    // cas-71f4: a newest message still "Sending…" holds the working line back
    // (threadModel), so it is not a flip to repaint for.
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

  /**
   * A work disclosure the reader opened or closed changed its own node's
   * height (cas-ff22): its control stays where the reader tapped it, and a
   * thread that was following its tail stops following until they return,
   * so the rows they opened are not pinned away under them.
   */
  private holdWorkBlock(node: HTMLElement, before: number): void {
    const drift = node.getBoundingClientRect().top - before;
    if (Math.abs(drift) >= 1) this.element.scrollTop += drift;
    this.scrolledTo = this.element.scrollTop;
    this.lastContentHeight = this.element.scrollHeight;
    // Loading may still fit in the viewport. Opening work is reading intent:
    // its later detail must not resume tail-following when it grows.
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
    // Facts expire without any new event, so the line re-reads its phase each
    // second while one is shown, not only while it is busy.
    if (phase && this.phaseClock === undefined) {
      this.phaseClock = setInterval(() => { if (this.element.isConnected) this.refreshWorking(); }, 1000);
    }
  }

  /** Moving values change in place; a new state or step re-renders the line. */
  private syncPhase(node: HTMLElement | undefined, phase: PhaseLine): void {
    const clock = node?.querySelector(".phase-clock");
    if (clock && phase.elapsed !== undefined) clock.textContent = phase.elapsed;
    const time = node?.querySelector("time");
    if (time && phase.lastActivityAt && time.dateTime !== phase.lastActivityAt) {
      time.dateTime = phase.lastActivityAt;
      time.textContent = new Date(phase.lastActivityAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" });
    }
  }

  /**
   * Folded statuses: a rounded box clamped at three lines. "Show full update"
   * opens the whole run — every folded update in order, latest last — and is
   * offered whenever the run hides something: earlier updates, or a latest
   * update that overflows the clamp.
   */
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
    // A single status can still overflow three lines at a narrow width; offer
    // the way in once layout says the clamp hid something.
    if (more.hidden && typeof requestAnimationFrame !== "undefined") requestAnimationFrame(() => syncClampPill(node));
  }

  private renderGroup(node: HTMLElement, group: ThreadGroup): void {
    const document = node.ownerDocument;
    node.className = `turn ${group.side === "you" ? "you" : "sup"}`;
    // F19 (cas-17e3): a screen reader hears who spoke and when, not bare
    // paragraphs and times. The visible time stays for sighted readers.
    const spoken = group.side === "you" ? { name: "You" } : this.spokenSpeakerOf(group.turns[0]?.event.session);
    speaker(node, group.turns[0]?.kind === "progress" ? `${spoken.name}, progress` : spoken.name, group.time, group.clockAhead, "description" in spoken ? spoken.description : undefined);
    // Bubbles are keyed too: a later turn re-derives the earlier one's corner
    // classes without replacing its node, so a selection or focus inside it
    // survives the update.
    const existing = new Map<string, HTMLElement>();
    for (const child of node.querySelectorAll<HTMLElement>(":scope > [data-key]")) existing.set(child.dataset.key!, child);
    const children: HTMLElement[] = [];
    // cas-8e0a F01: a bubble rebuilt while focus is inside it (Take control
    // leaves a refused message once it succeeds) hands focus to its
    // replacement instead of dropping it to the page body.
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
          // Beside the bubble it replaces, so a running page can move across without reloading.
          if (previous.parentNode === node) previous.before(bubble);
          const fences = bubble.querySelectorAll<HTMLElement>(".code-frame");
          // Ask/blocker bodies carry their attachment nodes inside the object.
          const nested = [...previous.querySelectorAll<HTMLElement>("[data-attachment-signature]")];
          [...bubble.querySelectorAll<HTMLElement>("[data-attachment-signature]")].forEach((sheet, index) => {
            const kept = nested[index];
            if (kept && kept.dataset.attachmentSignature === sheet.dataset.attachmentSignature) putInPlace(sheet, kept);
          });
          const cards = [...previous.querySelectorAll<HTMLElement>(".reply-file-card")];
          for (const holder of bubble.querySelectorAll<HTMLElement>(".reply-file-pending")) {
            const kept = cards.findIndex((card) => card.dataset.filePath === holder.dataset.filePath);
            if (kept >= 0) putInPlace(holder, cards.splice(kept, 1)[0]!);
          }
          // A drawn fence (live HTML, a diagram, a deck) stays; one that fell back to source gets another try.
          const frames = [...previous.querySelectorAll<HTMLElement>(".code-frame:not(:has([data-rich-state='fallback']))")];
          for (const frame of fences) {
            const kept = frames.findIndex((drawn) => fenceIdentity(drawn) === fenceIdentity(frame));
            if (kept >= 0) putInPlace(frame, frames.splice(kept, 1)[0]!);
          }
        }
        bubble.classList.add("conversation-turn");
        bubble.dataset.testid = "conversation-turn";
        bubble.dataset.key = turn.key;
        bubble.dataset.signature = signature;
        // Receipt-only changes rebuild the bubble, while media keeps its DOM,
        // playback and in-flight URL request when the attachment is unchanged.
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

  /**
   * cas-b00c (journey F19): two or more unconfirmed messages in a row read as
   * one notice, not a stack of warning cards each with its own Retry. Maps a
   * turn's index in the group to its place in such a run.
   */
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

  /** Open (or close) one unconfirmed run, and keep the keyboard user's place. */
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
      // Held while the machine is unreachable (cas-0978): not on the wire yet,
      // and it can auto-send once within the disclosed two-minute wait.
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
      // A MessageQueued receipt proves durable acceptance, not a supervisor
      // handoff. Only the daemon's transport evidence earns Delivered/the tick.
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
      // cas-b00c: one notice for the run, on its last message; the earlier
      // ones are quiet records of what was sent. Review opens each with its
      // own Retry.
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
      // Journey F10: the supervisor has spoken since, so this send most
      // likely arrived. The card settles to a quiet record: no warning and no
      // primary Retry inviting a duplicate. cas-470e: the copy says to send
      // it again only if it was missed, so a quiet text-weight "Send again"
      // is right there; the operator never has to retype the message.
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
      // cas-1622: the receipt for this send never came. It is not refused —
      // it may well have arrived — so it does not claim "Not sent". It stops
      // saying "Sending…" forever, says what is unknown in the operator's
      // words (Cassy, not "the hub": journey F10), and offers Retry, warning
      // that a retry may reach the supervisor twice.
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused conversation-unconfirmed"; state.setAttribute("role", "status");
      state.dataset.testid = "conversation-unconfirmed";
      const glyph = document.createElement("template"); glyph.innerHTML = WARN;
      const label = document.createElement("b"); label.textContent = "Not confirmed";
      const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason";
      // cas-71f4 (journey F20): the project's supervisor, never the codename.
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
      // F6: the edited version went out, so this one is only a record. It
      // collapses and offers no Retry — one tap would resend the text the
      // operator just corrected.
      bubble.dataset.replaced = "true";
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused conversation-replaced"; state.setAttribute("role", "status");
      const label = document.createElement("b"); label.textContent = "Not sent";
      const separator = document.createElement("span"); separator.textContent = " · ";
      const reason = document.createElement("span"); reason.className = "conversation-refused-reason"; reason.dataset.testid = "conversation-refused-reason"; reason.textContent = "replaced by your edit";
      state.append(label, separator, reason);
      bubble.append(state);
    } else if (send.state === "error") {
      // P8 (cas-b1ee): a refused send must not read as delivered. The bubble
      // drops its fill for a dashed critical outline; the label leads with a
      // warning glyph and "Not sent", then the refusal in plain words (F6):
      // why it did not go and the step that gets it through.
      const state = document.createElement("span");
      state.className = "conversation-delivery conversation-refused"; state.setAttribute("role", "status");
      const glyph = document.createElement("template"); glyph.innerHTML = WARN;
      const label = document.createElement("b"); label.textContent = "Not sent";
      // The separator is for the reader; on screen the reason takes its own line.
      const separator = document.createElement("span"); separator.className = "sr-only"; separator.textContent = " · ";
      const plain = refusal(send.error);
      // cas-8e0a: once this device holds control, the control refusal is
      // resolved. The message still was not sent, but Retry now goes through,
      // so the copy says so and Take control leaves the message.
      const resolved = plain.action === "take-control" && this.options.controlHeld?.() === true;
      // cas-1730: another device holds control and this one cannot take it
      // over, so the next step is to wait for its release, as the composer says.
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
          // Journey F5: a take the hub will refuse again is not offered as
          // pressable. It says who is being waited on, keeps its place (and
          // keyboard focus) in the message, and turns back into Take control
          // when the lease is released.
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
          // cas-b00c (journey F18): while another device holds control a
          // retry can only be refused again, so it is not pressable either.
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

  /**
   * cas-16eed: a failed send can leave the thread, and the unsent chip brings
   * it back. On a touch screen it swipes off sideways; for a mouse or the
   * keyboard a Dismiss control sits in the card's corner, last in its tab
   * order, so Take control, Edit and Retry keep their row.
   */
  private dismissable(document: Document, bubble: HTMLElement, send: ConversationSend): void {
    bubble.dataset.swipe = "dismiss";
    const dismiss = document.createElement("button"); dismiss.type = "button"; dismiss.className = "conversation-dismiss";
    // cas-b00c (journey F19): an unconfirmed message may well have arrived;
    // only the notice about it is dismissed, not a message called unsent.
    dismiss.setAttribute("aria-label", send.state === "unconfirmed" ? "Dismiss this notice" : "Dismiss unsent message");
    dismiss.title = "Dismiss";
    dismiss.innerHTML = CLOSE;
    dismiss.onclick = () => this.dismissSend(send, bubble);
    bubble.append(dismiss);
    bindSwipeDismiss(bubble, { onDismiss: () => this.dismissSend(send, bubble) });
  }

  /**
   * A plain reply is a bubble; with a registered sheet renderer its artifacts
   * are laid on the thread beside it, not inside it (Pebble 4: no bubble
   * around a sheet). A custom ask/blocker object keeps its attachments inside,
   * where its own body() put them. Without a sheet renderer the link rows stay
   * in the bubble.
   */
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
      // An attachment-only turn is the sheet alone; an empty bubble would be a blank pebble.
      if (sheets.length && !bubble.textContent?.trim() && !bubble.querySelector(".evi")) bubble.classList.add("bub-empty");
    }
    bubble.dataset.kind = kind;
    // cas-97d58 F05 (supersedes cas-e6d2's always-visible receipt): keeping a
    // reply is the normal state, so it shows nothing and is not read out
    // after every turn; data-stored carries it for tests and tooling. Only a
    // reply this device has not kept says so, as a plain line in the card.
    if (reply.device_persisted !== undefined) {
      bubble.dataset.stored = reply.device_persisted ? "true" : "false";
      // Only a reply whose storing failed, never one still being written (a
      // line that appeared and vanished on every reply shifted the thread).
      if (!reply.device_persisted && reply.device_store_failed) {
        const receipt = document.createElement("small");
        receipt.className = "reply-storage-receipt"; receipt.dataset.testid = "reply-storage-receipt";
        receipt.textContent = "Not kept on this device yet";
        bubble.append(receipt);
      }
    }
    bubble.dataset.replyTo = reply.reply_to === null ? "" : String(reply.reply_to);
    // cas-e829: an answer to another session's turn stays in this thread and
    // only names what it answers; the earlier session itself is read-only.
    if (reply.reply_to_session) bubble.prepend(earlierReplyQuote(document, reply.reply_to_session, this.earlierQuestion(reply)));
    return { bubble, sheets };
  }

  private syncReplyFolds(): void {
    for (const bubble of this.msgs.querySelectorAll<HTMLElement>(".bub.conversation-turn[data-key]")) {
      const rule = this.foldReplies.get(bubble.dataset.key!);
      if (!rule) continue;
      const body = bubble.querySelector(":scope > .reply-fold-content") ?? bubble;
      // Folding wraps the reply's nodes, which would reload a running page, so a
      // reply that names an HTML file never folds, before its card is drawn or after.
      const keepVisible = [...body.children].some(node => markdownKeepsVisible.has(node))
        || [...bubble.querySelectorAll<HTMLElement>("[data-file-path]")].some(node => /\.html?$/i.test(node.dataset.filePath!) && !node.closest(".reply-markdown-document"));
      syncReplyFold(bubble, rule.key, rule.eligible && !keepVisible, () => {
        this.following = false;
        this.placePending = false;
        const top = this.element.scrollTop;
        return () => {
          this.element.scrollTop = top;
          this.scrolledTo = this.element.scrollTop;
          this.lastContentHeight = this.element.scrollHeight;
          this.jump.hidden = false;
          this.notePlace();
        };
      });
    }
  }

  /**
   * Scroll to the tail and follow it again: the composer took focus (the phone
   * keyboard is coming up), so the latest turn and the pinned ask must be the
   * thing above the field, whatever the operator had scrolled to before.
   */
  followTail(): void {
    if (this.disposed) return;
    this.following = true;
    this.pin();
  }

  /**
   * Pin a thread that is following its tail, unless it sits where this view
   * did not see it go: a reader's scroll whose event is not dispatched yet,
   * or a re-mount's reset. Then the next frame decides (cas-100f).
   */
  private pinUnlessUnseen(): void {
    if (this.pinDeferred) return;
    if (Math.abs(this.element.scrollTop - this.scrolledTo) <= 1) { this.pin(); return; }
    this.pinDeferred = true;
    requestAnimationFrame(() => {
      if (this.disposed || !this.pinDeferred) return;
      this.pinDeferred = false;
      if (this.following) this.pin();
    });
  }

  private pin(): void {
    this.element.scrollTop = this.element.scrollHeight;
    this.scrolledTo = this.element.scrollTop;
    this.lastContentHeight = this.element.scrollHeight;
    this.jump.hidden = true;
    if (this.pinPending) return;
    this.pinPending = true;
    requestAnimationFrame(() => {
      if (this.disposed) return;
      // cas-c2cb: a reader who moved focus off the tail meanwhile stopped
      // following it; the frame-late re-pin leaves them where they went.
      if (this.following) {
        this.element.scrollTop = this.element.scrollHeight;
        // Late preview layout can shrink this pin before another resize.
        // Its queued scroll must compare against this position, not the
        // synchronous pin's older offset and appear to be a reader's scroll.
        this.scrolledTo = this.element.scrollTop;
        this.lastContentHeight = this.element.scrollHeight;
      }
      requestAnimationFrame(() => { this.pinPending = false; });
    });
  }

  dispose(): void { this.disposed = true; clearInterval(this.phaseClock); this.threadScroll.dispose(); this.resize?.disconnect(); this.contentChanges?.disconnect(); this.element.remove(); this.pinned.remove(); this.unsent.remove(); this.jump.remove(); }
}

/** Show the expand pill on a lone folded status only while the three-line clamp is hiding text. */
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

/** Names a message group for assistive tech: "You, 12:45" or "<supervisor>, 12:45". */
function speaker(node: HTMLElement, who: string, time: string | undefined, clockAhead = false, description?: string): void {
  node.setAttribute("role", "group");
  node.setAttribute("aria-label", joinSpoken([who, time, clockAhead && CLOCK_AHEAD]));
  if (description) node.setAttribute("aria-description", description); else node.removeAttribute("aria-description");
}

/** The quiet hint beside a time that is the arrival time, not the machine's own stamp (cas-1f13). */
export const CLOCK_AHEAD = "machine clock ahead";
const CLOCK_AHEAD_TITLE = "This machine's clock is ahead of yours, so this shows when the message arrived.";

/** A group's one visible time, with the clock-ahead hint when it applies. */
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

/** Swap a fresh node for the drawn one it stands for. */
function putInPlace(fresh: HTMLElement, drawn: HTMLElement): void {
  placeBefore(fresh.parentElement!, drawn, fresh);
  fresh.remove();
}

/** A fence is the same one when its name, kind and source are. */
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

const markdownKeepsVisible = new WeakSet<Element>();

/**
 * Prose paragraphs plus evidence tables. Attachments follow: as sheets when a
 * renderer is registered, as link rows otherwise, or not at all when the
 * caller lays the sheets beside the bubble itself (`attachments: "none"`).
 */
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
    // Intrinsic table layout shares column widths across rows, preserving each
    // word's minimum width. The outer sheet owns overflow on narrow screens.
    const body = document.createElement("tbody");
    const evidence = (text: string): boolean => /^(?:[+-]?\d[\d,.]*(?:\s*(?:%|ms|s|x))?|(?:\d+\s+)?(?:pass(?:ed)?|ok|green|✓|flakes?|flaky|warn(?:ing)?|skipped|fail(?:ed)?|error|red))$/i.test(plainTextMarkdown(text).trim());
    const evidenceColumns = Array.from({ length: columns }, (_, index) => {
      const values = block.table.rows.map(row => row[index] ?? "").filter(value => value.trim());
      return values.length > 0 && values.every(evidence);
    });
    // One alignment per column, header included: the rule's, else right only for
    // an all-numeric column. Per-cell alignment zig-zagged mixed columns (cas-72ff).
    const alignments = evidenceColumns.map((numeric, index) => block.table.align?.[index] ?? (numeric ? "right" : "left"));
    const row = (cells: string[], head: boolean): HTMLElement => {
      const line = document.createElement("tr"); line.className = head ? "evi-row evi-head" : "evi-row";
      for (let index = 0; index < columns; index += 1) {
        const text = cells[index] ?? "";
        // A blank corner (`| | time |`) labels nothing: an empty cell, not a nameless header.
        const header = head && text.trim() !== "";
        const cell = document.createElement(header ? "th" : "td"); if (header) cell.setAttribute("scope", "col");
        appendInline(document, cell, text);
        cell.dataset.align = alignments[index]!;
        if (evidenceColumns[index]) cell.classList.add("evi-number");
        // cas-239c: a one-token identifier in the first column (cas-239c, hub-web) never splits at its hyphen.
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
    for (const format of ["Markdown", "CSV"] as const) {
      const copy = document.createElement("button"); copy.type = "button"; copy.textContent = `Copy ${format}`;
      copy.addEventListener("click", () => {
        clearTimeout(copyStatusTimer);
        void (async () => {
          copy.disabled = true; status.textContent = "Copying…";
          try {
            const clipboard = document.defaultView?.navigator.clipboard;
            if (!clipboard?.writeText) throw new Error("Clipboard unavailable");
            const text = format === "Markdown" ? block.source : tableCsv([...native.rows].map(row => [...row.cells].map(cell => cell.textContent ?? "")));
            await clipboard.writeText(text);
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

/** Without a machine to ask, an inline image stays the reply's own text. */
function withReplyImages(nodes: HTMLElement[], context: TurnRenderContext | undefined): HTMLElement[] {
  const resolve = replyImageResolver;
  const resolveMedia = (reference: string, page?: boolean) => context && resolve ? resolve(reference, context, page) : Promise.resolve(undefined);
  hydrateReplyImages(nodes, resolveMedia);
  hydrateReplyFiles(nodes, resolveMedia);
  hydrateReplyFences(nodes, resolveMedia);
  return nodes;
}

export type { ConversationEvent };
