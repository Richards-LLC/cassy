import type { SessionEndOutcome } from "./types";
import { appSwitcherMarkup, projectExplorerLinkMarkup } from "./app-switcher";
import { cloudBrand, cloudBrandSwitcher, escapeHtml, projectTitle } from "./cloud-brand";
import { fireworkButtonMarkup } from "./firework-picker";
import { setHtml, trustedHtml } from "./html";
import { machineMonogram } from "./machine-accent";
import { menuButtonAttributes } from "./menu";
import { modelLabel, providerAvatarMarkup } from "./provider-mark";

export interface ConversationShellModel {
  ended?: SessionEndOutcome;
  supervisor?: string;
  projectDir?: string;
  host?: string;
  /** The supervisor's harness (hub catalog): its provider mark leads the heading. */
  harness?: string;
  /** The supervisor's model and effort (cas-2dcc), when the hub reports them. */
  model?: string;
  effort?: string;
  /** Which supervisor controls this harness has measured; with none, the header keeps its plain model label. */
  controls?: { model: boolean; usage: boolean; usageText: string };
  /** Observed connection state, when the caller has one. */
  connectionLabel?: string;
  selected: boolean;
  loaded: boolean;
  paired: boolean;
  /** The list search's text, kept across shell rebuilds. */
  searchQuery?: string;
  /** Offer the Ctrl K hint in the search placeholder (not on a phone). */
  keyboardHint?: boolean;
  /**
   * New session (cas-0f51): "ready" when a paired machine lets this browser
   * start sessions, "grant" when none does yet (the button becomes the way to
   * allow it); absent with no machine paired.
   */
  launch?: "ready" | "grant";
  /** Commander ↔ Explorer (cas-eaa3): Explorer's URL for this view, or null when no cloud origin is configured. */
  explorerHref?: string | null;
}

/**
 * The list header's New session control (cas-865c). It is named by its goal
 * in both states: where no paired machine lets this browser start sessions
 * yet, the same control opens the sheet's grant view, which explains the
 * permission, instead of reading like a toggle ("Allow new sessions").
 */
export function newSessionButtonMarkup(launch: ConversationShellModel["launch"]): string {
  if (!launch) return "";
  return `<button id="new-session-toggle" class="new-session-toggle" type="button" aria-haspopup="dialog"${launch === "grant" ? ' data-launch-grant="true"' : ""}><span aria-hidden="true">+</span> New session</button>`;
}

export const CONVERSATION_SEARCH_LABEL = "Search conversations";
export const CONVERSATION_SEARCH_PLACEHOLDER = "Search conversations (Ctrl K)";
/** Without a keyboard shortcut to offer (a touch device, or narrower than the
 * palette's breakpoint), the placeholder names the search alone (journey F10). */
export const CONVERSATION_SEARCH_PLACEHOLDER_TOUCH = "Search conversations";
/** Where the Ctrl K hint is worth printing: a fine pointer (so, in practice, a
 * keyboard) and wide enough that the palette it leads to is on screen. */
export const KEYBOARD_HINT_MEDIA_QUERY = "(any-pointer: fine) and (min-width: 500px)";

type PlatformNavigator = { readonly platform?: string; readonly userAgentData?: { readonly platform?: string } };

/** Apple keyboards print ⌘ where every other keyboard prints Ctrl. */
export function applePlatform(nav: PlatformNavigator | undefined = typeof navigator === "undefined" ? undefined : navigator as PlatformNavigator): boolean {
  return /mac|iphone|ipad|ipod/i.test(nav?.userAgentData?.platform || nav?.platform || "");
}

/** The palette shortcut as this keyboard prints it: every surface that names
 * it (the list search, the Appearance tooltip) reads the same one, so a Linux
 * browser never shows ⌘K beside Ctrl K (journey F16). Both chords work
 * everywhere. */
export function paletteShortcutLabel(apple = applePlatform()): string {
  return apple ? "⌘K" : "Ctrl K";
}

export function conversationSearchPlaceholder(keyboardHint: boolean, shortcut = paletteShortcutLabel()): string {
  if (!keyboardHint) return CONVERSATION_SEARCH_PLACEHOLDER_TOUCH;
  return shortcut === "Ctrl K" ? CONVERSATION_SEARCH_PLACEHOLDER : `${CONVERSATION_SEARCH_LABEL} (${shortcut})`;
}

/**
 * cas-d043 G02/H11: from the search box, the open conversation's Raw output
 * and Interrupt sat 11–12 Tab stops away, past every row and the footer. The
 * first stop after the search skips there; it shows only while focused.
 */
export const SKIP_TO_CONVERSATION = '<button id="skip-to-conversation" class="skip-link" type="button">Skip to the conversation</button>';

/** The list's visible name search (journey F8): filters rows by project,
 * machine or supervisor. Ctrl/Cmd+K focuses it; pressed again from the field,
 * it opens the command palette. */
export function conversationSearchMarkup(query = "", keyboardHint = true): string {
  return `<div class="conversation-search" role="search"><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true" focusable="false"><circle cx="8.5" cy="8.5" r="5.5"/><path d="M13 13l4 4"/></svg><input id="conversation-search" type="search" aria-label="${CONVERSATION_SEARCH_LABEL}" aria-controls="conversation-list" aria-keyshortcuts="Control+K Meta+K" placeholder="${conversationSearchPlaceholder(keyboardHint)}" autocomplete="off" spellcheck="false" enterkeyhint="go" value="${escapeHtml(query)}"></div>`;
}

/** The list's empty line while a search hides every row. */
export function conversationNoMatchText(query: string): string {
  return `No conversation matches “${query.trim()}”. Search looks at project, machine and supervisor names.`;
}

/** Compose is a YOU action: the button takes the operator's constant colour
 * (--you-bg at :root). On a phone it is a labelled bar in the
 * list's own flow, above the status footer, not a floating icon (journey F15). */
export const composeFabMarkup = '<button id="compose-fab" class="compose-fab" type="button" aria-label="Write to a supervisor"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M12 5v14M5 12h14"/></svg><span class="compose-fab-label">Write to a supervisor</span></button>';

/**
 * One identity/action row above the thread. The project and observed state
 * share line 1; model, machine and session form the supporting line. Phone
 * keeps Raw output and Interrupt direct and groups secondary actions in a
 * native popover. All controls retain their accessible names and IDs.
 */
/** A machine label's trailing operating-system word, as in "Studio Mac · macOS". */
const HOST_OS = /^(.*\S)(\s·\s(?:macOS|Linux|Windows|FreeBSD|OpenBSD|NetBSD|ChromeOS|iPadOS|iOS|Android|Ubuntu|Debian|Fedora|WSL))$/i;

/**
 * The machine label with its OS word in its own span (journey F14): on a
 * phone the header drops " · macOS" before it truncates the codename.
 */
export function hostMarkup(host: string): string {
  const match = HOST_OS.exec(host);
  return match ? `${escapeHtml(match[1])}<span class="host-os">${escapeHtml(match[2])}</span>` : escapeHtml(host);
}

/**
 * The phone's way to this session's Attention (cas-5c22). The rail that lists
 * attention beside the thread on a desktop is not shown on a phone, so a live
 * delivery problem had no sign there. Hidden until the session has an open
 * item; main.ts fills the count and opens the rail as a sheet.
 */
const CONVERSATION_ATTENTION_BUTTON = `<button id="conversation-attention" class="conversation-attention" type="button" aria-haspopup="dialog" hidden><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M10 3.2 18 17H2z"/><path d="M10 8.5v3.6"/><path d="M10 14.6v.1"/></svg><span class="action-label">Attention</span><span class="conversation-attention-count" data-testid="conversation-attention-count"></span></button>`;

/** Badge text and accessible name for the session's open attention items. */
export function conversationAttentionBadge(count: number): { hidden: boolean; text: string; label: string } {
  return { hidden: count < 1, text: String(count), label: `Attention: ${count} item${count === 1 ? "" : "s"} for this session` };
}

/** Show work (cas-ff22): a list with a quiet leading tick, the thread's work rows. */
const SHOW_WORK_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M4 7h2M4 12h2M4 17h2M9 7h11M9 12h11M9 17h7"/></svg>';
const RAW_OUTPUT_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M12 15h5"/></svg>';
const INTERRUPT_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" focusable="false"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>';

/** "Interrupt the cas-src supervisor": the project's supervisor, never the codename (journey F20). */
export function interruptLabel(project: string | undefined): string {
  return project ? `Interrupt the ${project} supervisor` : "Interrupt the supervisor";
}

/**
 * The conversation's own actions (cas-0546): Raw output opens a read-only
 * drawer over the supervisor's terminal text, Interrupt stops what the
 * supervisor is doing. Each names its reason when it is unavailable, in a
 * description beside it (applyActionAvailability), instead of disappearing.
 */
export function conversationActionsMarkup(project: string | undefined, rows?: { model?: string; usage?: string }): string {
  return `<span class="conversation-header-actions" data-testid="conversation-header-actions"><button id="conversation-raw-output" class="conversation-action btn btn-secondary" type="button" aria-haspopup="dialog" aria-expanded="false" aria-label="Raw output">${RAW_OUTPUT_ICON}<span class="action-label">Raw output</span></button><button id="conversation-interrupt" class="conversation-action btn btn-destructive" type="button" aria-label="${escapeHtml(interruptLabel(project))}">${INTERRUPT_ICON}<span class="action-label">Interrupt</span></button><button id="conversation-more" class="conversation-action conversation-more-toggle btn btn-secondary btn-icon" type="button" ${menuButtonAttributes} aria-controls="conversation-more-menu" aria-label="More conversation actions">⋯<span class="conversation-more-count" hidden></span></button><span id="conversation-more-menu" class="conversation-more-menu" popover="auto" role="group" aria-label="Conversation actions">${controlRowMarkup("model", "Model", rows?.model)}${controlRowMarkup("usage", "Usage", rows?.usage)}<button id="conversation-commands" class="conversation-action btn btn-secondary btn-icon" type="button" aria-label="Supervisor commands" ${menuButtonAttributes} aria-controls="supervisor-command-palette"><svg class="action-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="2" y="4" width="16" height="12" rx="2"/><path d="M5 8h1m3 0h1m3 0h1M5 11h1m3 0h1m3 0h1M6 14h8"/></svg><span class="action-label">Commands</span></button><button id="conversation-show-work" class="conversation-action btn btn-secondary" type="button" aria-pressed="false" aria-label="Show work">${SHOW_WORK_ICON}<span class="action-label">Show work</span></button>${CONVERSATION_ATTENTION_BUTTON}<button id="conversation-fleet" class="conversation-fleet conversation-action btn btn-secondary" type="button" aria-haspopup="dialog" aria-expanded="false" aria-label="Tasks &amp; progress">Tasks &amp; progress</button></span><span id="conversation-show-work-reason" hidden></span><span id="conversation-raw-output-reason" hidden></span><span id="conversation-interrupt-reason" hidden></span></span>`;
}

/** A phone's way to a control: the first rows of the ⋯ sheet, each with its current value. Hidden on a desktop, where the header pill is the way. */
function controlRowMarkup(kind: "model" | "usage", name: string, value: string | undefined): string {
  return value === undefined ? "" : `<button id="conversation-${kind}-row" class="conversation-action conversation-control-row btn btn-secondary" type="button" aria-label="${escapeHtml(`${name}: ${value}`)}" aria-controls="supervisor-controls-panel"><span class="action-label">${name}</span><span class="control-value">${escapeHtml(value)}</span><span class="control-chevron" aria-hidden="true">›</span></button>`;
}

/** The model label, as a pill that opens the picker once the harness's controls are measured, then the usage pill. */
function modelControlsMarkup(model: ControlsHeader): string {
  const label = modelLabel(model.harness, model.model, model.effort);
  if (!label) return "";
  const { controls } = model;
  if (!controls?.model && !controls?.usage) return `<span class="conversation-model">${escapeHtml(label)}</span>`;
  const pill = (kind: "model" | "usage", text: string, spoken: string) => `<button id="conversation-${kind}-pill" class="conversation-pill" type="button" aria-controls="supervisor-controls-panel" aria-label="${escapeHtml(spoken)}"><span class="pill-text">${escapeHtml(text)}</span><span class="pill-chevron" aria-hidden="true">▾</span></button>`;
  return `<span class="conversation-model">${controls.model ? pill("model", label, `Model: ${label}`) : `<span class="pill-text">${escapeHtml(label)}</span>`}${controls.usage ? pill("usage", controls.usageText, `Usage: ${controls.usageText}`) : ""}</span>`;
}

type ControlsHeader = Pick<ConversationShellModel, "harness" | "model" | "effort" | "controls">;
function controlRows(model: ControlsHeader): { model?: string; usage?: string } | undefined {
  const { controls } = model;
  return controls?.model || controls?.usage ? { ...(controls.model ? { model: modelLabel(model.harness, model.model, model.effort) ?? "" } : {}), ...(controls.usage ? { usage: controls.usageText } : {}) } : undefined;
}

/** Bring an open header's pills and phone rows to what the supervisor's command list now allows, without rebuilding the shell. True when it changed them. */
export function syncModelControls(root: ParentNode, model: ControlsHeader): boolean {
  const host = root.querySelector<HTMLElement>(".conversation-host");
  const menu = root.querySelector<HTMLElement>("#conversation-more-menu");
  if (!host || !menu) return false;
  const rows = controlRows(model);
  const shown = (kind: string) => host.querySelector(`#conversation-${kind}-pill`) !== null;
  if (shown("model") === (rows?.model !== undefined) && shown("usage") === (rows?.usage !== undefined)) return false;
  const template = host.ownerDocument.createElement("template");
  setHtml(template, trustedHtml(`${modelControlsMarkup(model)}<span>${controlRowMarkup("model", "Model", rows?.model)}${controlRowMarkup("usage", "Usage", rows?.usage)}</span>`));
  const [label, rowNodes] = [template.content.firstElementChild, template.content.lastElementChild];
  host.querySelector(":scope > .conversation-model")?.remove();
  for (const row of menu.querySelectorAll(".conversation-control-row")) row.remove();
  if (label?.classList.contains("conversation-model")) host.prepend(label);
  if (rowNodes) menu.prepend(...rowNodes.children);
  return true;
}

export function conversationHeaderMarkup(model: ConversationShellModel): string {
  const host = model.host || "";
  // No project named: the codename is the title and the host line names only the machine (cas-1ca1 F03).
  const project = projectTitle(model.projectDir);
  const supervisor = model.supervisor || "Supervisor unavailable";
  const title = project ?? supervisor;
  return `<header class="conversation-heading thead" data-testid="conversation-heading"><div class="conversation-topline"><button id="conversation-back" type="button"><span class="back-glyph" aria-hidden="true">‹</span><span class="back-label sr-only"> Conversations</span></button>${cloudBrand()}<div class="conversation-identity" data-testid="conversation-identity">${providerAvatarMarkup({ harness: model.harness, fallback: machineMonogram(host || model.supervisor || "?"), className: "conversation-avatar" })}<div class="id"><div class="conversation-title-line"><h1><b title="${escapeHtml(title)}"${project ? "" : ' class="codename"'}>${escapeHtml(title)}</b></h1><span id="conversation-connection" class="conversation-state status-chip" role="status" aria-label="Connection"${model.ended || model.connectionLabel ? "" : " hidden"}>${escapeHtml(model.ended ? "Ended" : model.connectionLabel ?? "")}</span></div><span class="conversation-host">${modelControlsMarkup(model)}<span class="host-where" title="${escapeHtml(project ? [host, supervisor].filter(Boolean).join(" · ") : host)}">${project ? `${host ? `<span class="host-machine" data-testid="host-machine">${hostMarkup(host)}</span><span class="host-sep"> · </span>` : ""}<span class="codename" data-testid="codename">${escapeHtml(supervisor)}</span>` : `<span class="host-machine" data-testid="host-machine">${hostMarkup(host)}</span>`}</span></span></div></div>${conversationActionsMarkup(project, controlRows(model))}</div></header>`;
}

/** Attachments use the authenticated hub upload API before the durable message send. */
export const ATTACH_SUPPORTED = true;
export const composerClipMarkup = `<button type="button" id="message-attach" class="composer-clip btn btn-secondary btn-icon btn-lg" title="Attach files" aria-label="Attach files"><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M14.8 9.1l-5 5a3.2 3.2 0 01-4.6-4.6l6-6a2.1 2.1 0 013 3l-6 6a1 1 0 01-1.4-1.4l5.3-5.3"/></svg></button>`;
const SEND_GLYPH = '<svg class="send-glyph" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true" focusable="false"><path d="M2.4 9.1l14.3-6.4c.7-.3 1.4.4 1.1 1.1l-6.4 14.3c-.3.7-1.4.6-1.5-.2l-.8-5.3-5.3-.8c-.8-.1-.9-1.2-.2-1.5z"/></svg>';

/**
 * The field and the button lead with the project, never the generated
 * codename (journey F13): "Message the cas-src supervisor" and "Send". The
 * codename is an identifier, not a name to read in prose; the header shows it.
 * The button's accessible name names the project's supervisor too, "Send to
 * the cas-src supervisor" (cas-71f4, journey F20).
 */
export function dressComposer(composer: HTMLElement, supervisor?: string, project?: string): void {
  composer.classList.add("conversation-composer");
  composer.dataset.testid = "conversation-composer";
  const heading = composer.querySelector("h2");
  if (heading) { heading.textContent = "Your message"; heading.classList.add("sr-only"); }
  const input = composer.querySelector("textarea");
  if (input) {
    // The longest wording that fits the field is chosen when the field is
    // laid out and again whenever it resizes, so a phone never shows a cut
    // "Message the gabber-studio supervi…" (cas-1e0f QA F01). The stylesheet
    // still ellipsises on one line as the last guard (journey F9).
    input.dataset.placeholders = JSON.stringify(composerPlaceholders(project));
    fitComposerPlaceholder(input);
    // Fit the reattached field after the shell's task yields. A microtask
    // forced another whole-page layout inside the conversation-opening click.
    requestAnimationFrame(() => { if (input.isConnected) fitComposerPlaceholder(input); });
    watchComposerPlaceholder(input);
    input.rows = 1;
    if (ATTACH_SUPPORTED && !composer.querySelector(".composer-clip")) input.insertAdjacentHTML("beforebegin", composerClipMarkup);
    if (!ATTACH_SUPPORTED) composer.querySelector(".composer-clip")?.remove();
  }
  const button = composer.querySelector<HTMLElement>("#message-send");
  if (button) {
    button.classList.add("send");
    button.setAttribute("aria-label", project ? `Send to the ${project} supervisor` : "Send to the supervisor");
    button.replaceChildren();
    button.insertAdjacentHTML("afterbegin", SEND_GLYPH);
    const text = composer.ownerDocument.createElement("span"); text.className = "send-label"; text.textContent = "Send";
    button.append(text);
  }
}

/**
 * The composer's placeholder wordings, longest first: the project's
 * supervisor, then the role. Never the codename, and
 * never a name cut inside the text (cas-1e0f QA F02).
 */
export function composerPlaceholders(project?: string): string[] {
  const name = project?.trim();
  // cas-71f4 (journey F20): no "Message <project>" step, which read as
  // messaging the project itself; the role is the short wording.
  return name ? [`Message the ${name} supervisor`, COMPOSER_ROLE_PLACEHOLDER] : [COMPOSER_ROLE_PLACEHOLDER];
}

export const COMPOSER_ROLE_PLACEHOLDER = "Message the supervisor";

/** The composer's resting placeholder before it is measured: the fullest wording. */
export function composerPlaceholder(project?: string): string {
  return composerPlaceholders(project)[0];
}

/** The first wording whose width fits `available` px; the last (shortest) when none does. */
export function fittingPlaceholder(candidates: readonly string[], available: number, measure: (text: string) => number): string {
  return candidates.find((text) => measure(text) <= available) ?? candidates[candidates.length - 1];
}

/**
 * Measure the field's placeholder wordings in its own font and keep the
 * longest that fits its text box. Not laid out yet (no width): keep the
 * fullest; the resize watch fits it once there is a box. While dictation
 * holds the placeholder, the fitted wording becomes the one it restores.
 */
export function fitComposerPlaceholder(field: HTMLTextAreaElement): void {
  // A read-only field keeps its read-only wording (cas-a56c); live regions own it.
  if (field.readOnly) return;
  let candidates: string[];
  try { candidates = JSON.parse(field.dataset.placeholders ?? "[]") as string[]; } catch { return; }
  if (!candidates.length) return;
  const document = field.ownerDocument;
  const view = document.defaultView;
  const current = field.dataset.restingPlaceholder ?? field.placeholder;
  // Unmeasurable (detached mid-rebuild, not laid out): keep a wording already
  // fitted for these candidates; the microtask and resize watch refit it.
  let chosen = candidates.includes(current) ? current : candidates[0];
  if (view && field.isConnected && field.clientWidth > 0) {
    const style = view.getComputedStyle(field);
    const available = field.clientWidth - parseFloat(style.paddingLeft || "0") - parseFloat(style.paddingRight || "0");
    const probe = document.createElement("span");
    probe.setAttribute("aria-hidden", "true");
    probe.style.cssText = "position:absolute;left:-10000px;top:0;visibility:hidden;white-space:pre;";
    probe.style.font = style.font;
    probe.style.letterSpacing = style.letterSpacing;
    document.body.append(probe);
    chosen = fittingPlaceholder(candidates, available, (text) => { probe.textContent = text; return probe.getBoundingClientRect().width; });
    probe.remove();
  }
  if (field.dataset.restingPlaceholder !== undefined) field.dataset.restingPlaceholder = chosen;
  else if (field.placeholder !== chosen) field.placeholder = chosen;
}

const watchedComposerFields = new WeakMap<HTMLTextAreaElement, ResizeObserver | null>();

/** Refit on every size change of the field (a rotation, a breakpoint, the rail opening) and once web fonts land. */
function watchComposerPlaceholder(field: HTMLTextAreaElement): void {
  if (watchedComposerFields.has(field)) return;
  // A field built in a <template> has an inert ownerDocument until insertion.
  const view = (field.ownerDocument.defaultView ?? (typeof window === "undefined" ? null : window)) as (Window & typeof globalThis) | null;
  const observer = view && typeof view.ResizeObserver === "function"
    ? new view.ResizeObserver(() => fitComposerPlaceholder(field)) : null;
  watchedComposerFields.set(field, observer);
  observer?.observe(field);
  void field.ownerDocument.fonts?.ready.then(() => fitComposerPlaceholder(field));
}

/** The unpaired list's lead; a second person is told where a link they were sent goes (cas-a56c). */
const UNPAIRED_LEAD = "Pair a machine to start your first conversation.";

/** The list's empty line: loading, unpaired, or paired with nothing live. */
export function conversationEmptyText(catalogLoaded: boolean, machineCount: number): string {
  return !catalogLoaded ? "Loading paired machines…" : machineCount === 0 ? `${UNPAIRED_LEAD} Got a pairing link from whoever runs it? Open it on this device.` : "No live supervisors listed. Start one with New session.";
}

/** What the list knows about one paired machine's session catalog. */
export interface MachineCatalogProgress {
  /** The hub has answered with a session catalog at least once in this visit. */
  catalogReceived: boolean;
  phase: string | undefined;
  /** cas-97d58 F16: the browser itself blocks the connection (Local network access denied). */
  browserBlocked?: boolean;
}

export type ConversationListState = { readonly kind: "loading" } | { readonly kind: "text"; readonly text: string };

/**
 * What an empty conversation list shows (journey F14). Until browser storage
 * and the machines' first catalog responses arrive it is a loading skeleton,
 * never "Not paired" or "No live supervisors". The empty copy needs an actual
 * empty catalog; a machine that could not be reached on its first attempt is
 * named as unreachable instead of being read as "nothing live".
 */
export function conversationListState(storageLoaded: boolean, machines: readonly MachineCatalogProgress[]): ConversationListState {
  if (!storageLoaded) return { kind: "loading" };
  if (machines.length === 0) return { kind: "text", text: conversationEmptyText(true, 0) };
  const unanswered = machines.filter((machine) => !machine.catalogReceived);
  // Still on a first attempt: no answer yet, and no failure either.
  if (unanswered.some((machine) => machine.phase !== "failed" && machine.phase !== "backoff")) return { kind: "loading" };
  // cas-97d58 F16: when this browser blocks every machine, the cause is the
  // browser, not "check that the machines are awake". The permission notice
  // beside it carries the one remedy (cas-7c37f).
  if (unanswered.length === machines.length && unanswered.every((machine) => machine.browserBlocked)) return { kind: "text", text: "This browser is blocking its connection to your paired machines." };
  if (unanswered.length === machines.length) return { kind: "text", text: "Can't reach your paired machines yet. Cassy keeps retrying; check that the machines are awake and on your network." };
  return { kind: "text", text: conversationEmptyText(true, machines.length) };
}

/** Three placeholder rows in the list's own geometry; "loading" is not announced. */
export function conversationSkeletonMarkup(): string {
  const row = '<span class="conversation-skeleton-row" aria-hidden="true"><span class="conversation-skeleton-avatar"></span><span class="conversation-skeleton-lines"><span></span><span></span></span></span>';
  return `<div class="conversation-skeleton"><span class="sr-only">Loading your conversations…</span>${row}${row}${row}</div>`;
}

/**
 * "cas-src on Atlas": whose tasks the phone Tasks sheet holds (cas-d043 G01).
 * The sheet covers the header that names them; the desktop rail sits beside
 * that header, so main.ts adds this line only while the sheet is open.
 */
export function contextSheetWhere(model: Pick<ConversationShellModel, "projectDir" | "supervisor" | "host">): string {
  const title = projectTitle(model.projectDir) ?? model.supervisor ?? "";
  const machine = (model.host || "").replace(HOST_OS, "$1");
  return [title, machine].filter(Boolean).join(" on ");
}

/**
 * The desktop context rail (P10). It holds only what the thread header does
 * not: open asks and blockers, task progress, the thread's attachments and
 * its attention events — each section starts hidden and syncContextRail
 * (context-rail.ts) reveals the ones with data. With none, the rail folds to
 * the 48px context track. No lockup, badge, supervisor or host: those live in
 * the header beside it.
 */
function contextRailMarkup(selected: boolean, projectExplorerHref: string | null = null): string {
  const sections = selected
    ? `<section class="context-section" data-section="progress" aria-labelledby="context-progress-heading" hidden><h2 id="context-progress-heading">Tasks &amp; progress</h2><section data-section="waiting" aria-labelledby="context-waiting-heading" hidden><h3 id="context-waiting-heading">Waiting on you</h3><ul class="context-list context-waiting" data-testid="context-waiting"></ul></section>${projectExplorerHref ? projectExplorerLinkMarkup(projectExplorerHref) : ""}<p class="status-stale" role="status" aria-label="Status freshness" hidden></p><div id="conversation-status-slot"></div></section>`
      + '<section class="context-section" data-section="attachments" aria-labelledby="context-attachments-heading" hidden><h2 id="context-attachments-heading">Attachments</h2><ul class="context-list context-attachments"></ul></section>'
      + '<section class="context-section" data-section="attention" hidden><div id="conversation-attention-slot"></div></section>'
    : "";
  const close = selected ? '<button class="context-sheet-close" type="button" aria-label="Close attention">×</button>' : "";
  return `<aside class="conversation-context" data-testid="conversation-context" aria-label="Conversation context" data-open="false" aria-hidden="true">${close}${sections}</aside>`;
}

/** Appearance & commands as a header icon button (P13): out of the phone thumb zone, named for assistive tech. */
export const appearanceButtonMarkup = (shortcut = paletteShortcutLabel()): string => `<button id="command-palette-toggle" class="icon-button" type="button" aria-label="Appearance &amp; commands" title="Appearance &amp; commands (${shortcut} twice)"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/></svg></button>`;

export function conversationShellMarkup(model: ConversationShellModel): string {
  const networkHelp = '<p id="network-access-help" class="compatibility-warning" role="status" hidden></p>';
  // First run: the welcome carries the one primary "Pair a machine". The list
  // header's chip is hidden beside it on wide screens (styles.css
  // .welcome-pairs) and, on a phone where the welcome is not shown, it is the
  // primary action itself.
  const welcomePairs = !model.selected && model.loaded && !model.paired;
  return `<div class="conversation-shell${model.selected ? " thread-open" : ""}${welcomePairs ? " welcome-pairs" : ""}" data-testid="conversation-shell">
    <aside class="conversation-sidebar" aria-label="Supervisor conversations">
      <header class="conversation-list-heading" data-testid="conversation-list-heading"><div class="conversation-list-top">${model.explorerHref === undefined ? cloudBrand() : cloudBrandSwitcher() + appSwitcherMarkup(model.explorerHref)}<span class="conversation-list-tools"><button id="accounts-toggle" type="button" class="icon-button" aria-label="Accounts" title="Accounts" aria-haspopup="dialog"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true" focusable="false"><circle cx="9" cy="8" r="3"/><path d="M3 21v-3a6 6 0 0 1 12 0v3M16 5a3 3 0 0 1 0 6M18 14a5 5 0 0 1 3 4v3"/></svg></button>${model.paired ? fireworkButtonMarkup() : ""}${appearanceButtonMarkup()}</span></div><div class="conversation-list-title">${model.selected ? "<h2>Conversations</h2>" : "<h1>Conversations</h1>"}${model.launch ? `<span class="conversation-list-actions">${newSessionButtonMarkup(model.launch)}</span>` : ""}</div><div id="theme-chip" class="theme-chip" data-testid="theme-chip" hidden></div>${model.paired ? `<div class="conversation-search-row">${conversationSearchMarkup(model.searchQuery, model.keyboardHint ?? true)}<div id="conversation-filters" class="conversation-filters" hidden></div></div>` : ""}${model.selected ? SKIP_TO_CONVERSATION : ""}</header>
      <nav id="conversation-list" aria-label="Choose a supervisor"></nav>
      <div id="conversation-empty" class="conversation-empty" data-testid="conversation-empty" hidden></div>
      ${!model.selected ? networkHelp : ""}
      ${model.paired ? composeFabMarkup : ""}
      <footer><div id="hub-footer-badges" class="hub-footer-badges" data-testid="hub-footer-badges" role="group" aria-label="Hub status"></div><div class="conversation-footer-actions"><button id="inbox-toggle" class="link-button" type="button" aria-haspopup="dialog">Operator inbox</button><button id="pair-toggle"${welcomePairs ? ' class="primary"' : ' class="link-button"'} type="button">Pair a machine</button></div></footer>
    </aside>
    <main class="conversation-main">
      ${model.selected ? `${conversationHeaderMarkup(model)}${networkHelp}<nav class="conversation-tabs" role="tablist" aria-label="Conversation views"><button id="conversation-tab" type="button" role="tab" aria-selected="true">Conversation</button><button id="team-tab" type="button" role="tab" aria-selected="false" tabindex="-1">Team</button></nav><section id="team-panel" class="team-panel" role="tabpanel" aria-labelledby="team-tab" tabindex="0" hidden></section><section id="conversation-pane-slot" role="tabpanel" aria-labelledby="conversation-tab" class="conversation-pane-slot"></section><div id="conversation-composer-slot" data-testid="conversation-composer-slot"></div>` : `<div class="conversation-welcome" data-testid="conversation-welcome"><span class="conversation-eyebrow">SUPERVISOR CONVERSATIONS</span><h2>Stay close to the work.</h2><p>${!model.loaded ? "Loading your paired machines…" : !model.paired ? "Pair a machine to read your supervisors’ words and talk to them here." : "Choose a project to read its supervisor’s words and send an instruction."}</p>${!model.paired && model.loaded ? '<button id="empty-pair" class="primary" type="button">Pair a machine</button><p class="conversation-welcome-inbox">Machine off? <button id="empty-inbox" class="link-button" type="button" aria-haspopup="dialog">Read your inbox</button> without pairing.</p>' : ""}</div>`}
    </main>
    ${contextRailMarkup(model.selected, model.explorerHref?.includes("project_id=") ? model.explorerHref : null)}
  </div>`;
}

/** The room a machine name keeps on a "machine · codename" line, in ch (cas-766c). */
export const MACHINE_KEEP_CH = 16;
/** The least a codename shows before it steps aside for the machine, in ch (cas-766c). */
export const CODENAME_KEEP_CH = 8;

/**
 * Fit a "machine · codename" line to `available` px (cas-766c). The machine
 * name is the one thing that says where a conversation runs, so it holds its
 * place; the generated codename yields:
 * 1. everything whole, if it fits;
 * 2. else the machine's OS word goes ("Studio Mac · macOS" → "Studio Mac"),
 *    so it is never cut mid-word;
 * 3. the codename ellipsises (CSS), down to CODENAME_KEEP_CH, while the
 *    machine keeps up to MACHINE_KEEP_CH;
 * 4. with no room even for that, the codename and its separator step aside
 *    and the machine ellipsises alone.
 * The line's title always carries the whole "machine · codename". Decided
 * from widths that don't depend on the current state, so it never flips.
 * True when the line fits whole, with nothing left to yield.
 */
export function fitMachineLine(line: HTMLElement | null | undefined, available: number, wholeCodename = false): boolean {
  if (!line) return true;
  line.classList.remove("os-dropped", "codename-squeezed", "machine-long", "machine-squeezed");
  const codename = line.querySelector<HTMLElement>(":scope > .codename");
  const machine = line.querySelector<HTMLElement>(":scope > .host-machine, :scope > .proj2-machine");
  // A dropped OS word is an accessibility helper: hidden from sight, still heard (cas-8526, cas-0546).
  const os = machine?.querySelector<HTMLElement>(".host-os");
  os?.classList.remove("sr-only");
  if (!codename || !machine || !(available > 0)) return !machine || machine.scrollWidth <= available;
  const ch = parseFloat(getComputedStyle(codename).fontSize) * 0.6;
  const separator = line.querySelector<HTMLElement>(":scope > .host-sep, :scope > .proj2-sep");
  const gap = separator?.getBoundingClientRect().width || 3 * ch;
  // Two pixels of slack: any overflow, even a fraction of a pixel, swaps the
  // last glyphs for an ellipsis (cas-d043 QA round 1).
  if (machine.scrollWidth + gap + codename.scrollWidth <= available - 2) return true;
  os?.classList.add("sr-only");
  if (machine.scrollWidth > MACHINE_KEEP_CH * ch) line.classList.add("machine-long");
  // cas-d043 QA round 1: the machine is never cut while any of the codename
  // shows ("Build Server Rack Sev… · patient…" on a 390px phone). It stays
  // whole beside at least CODENAME_KEEP_CH of codename (the whole codename
  // with `wholeCodename`, the phone header), or the codename steps aside and
  // the machine has the line to itself, ellipsising only then.
  const codenameNeeds = wholeCodename ? codename.scrollWidth : Math.min(codename.scrollWidth, CODENAME_KEEP_CH * ch);
  if (machine.scrollWidth + gap + codenameNeeds > available - 2) line.classList.add("codename-squeezed");
  return false;
}

/**
 * What the loaded-build badge holds: the version, then the Eastern load time
 * that steps aside in a brief header (`.badge-brief`). Screen readers get the
 * words the shorthand drops.
 */
export function loadedBadgeContent(doc: Document, parts: { version: string; time: string }): (Node | string)[] {
  const spoken = (words: string): HTMLElement => { const span = doc.createElement("span"); span.className = "sr-only"; span.textContent = words; return span; };
  const time = doc.createElement("span");
  time.className = "conversation-cassy-time";
  time.append(" · ", spoken("loaded "), parts.time, spoken(" ET"));
  return [spoken("cassy "), parts.version, time];
}

/**
 * Fit the supporting host line to the identity's available width. The machine
 * and the loaded badge never leave it. When the line does not fit whole, the
 * model's pills or plain label take their own row and the badge's time steps
 * aside (still heard) before the codename is cut. On a desktop the actions
 * beside the identity yield first: their words show only while the whole line
 * fits beside them, and they take the row under the identity while beside it
 * they would cut the machine or codename or cost more rows, so a wider header
 * never costs a row or the codename.
 */
export function fitConversationHost(root: ParentNode): void {
  const thread = root.querySelector<HTMLElement>(".conversation-reading");
  const top = thread?.scrollTop;
  measureConversationHost(root);
  if (thread && top !== undefined && thread.scrollTop !== top) thread.scrollTop = top;
  watchConversationPane(root);
}

const fittedPaneWidths = new WeakMap<HTMLElement, number>();

/**
 * The pane changes width without the window doing so (the rail's resize grip, a rail opening or closing), and the
 * header is fitted to that width: refit whenever it changes. The pane is watched, not the heading, because a refit
 * changes the heading's height and an observer must not resize its own target.
 */
function watchConversationPane(root: ParentNode): void {
  const heading = root.querySelector<HTMLElement>(".conversation-heading");
  const pane = heading?.closest<HTMLElement>(".conversation-main") ?? heading?.parentElement;
  if (!heading || !pane) return;
  const watched = fittedPaneWidths.has(pane);
  fittedPaneWidths.set(pane, pane.getBoundingClientRect().width);
  const view = heading.ownerDocument.defaultView as (Window & typeof globalThis) | null;
  if (watched || typeof view?.ResizeObserver !== "function") return;
  const observer = new view.ResizeObserver(() => {
    if (!pane.isConnected) observer.disconnect();
    else if (pane.getBoundingClientRect().width !== fittedPaneWidths.get(pane)) fitConversationHost(pane.ownerDocument);
  });
  observer.observe(pane);
}

function measureConversationHost(root: ParentNode): void {
  const identity = root.querySelector<HTMLElement>(".conversation-identity");
  const host = identity?.querySelector<HTMLElement>(".conversation-host");
  if (!identity || !host) return;
  const media = (query: string): boolean => identity.ownerDocument.defaultView?.matchMedia?.(query).matches === true;
  // cas-d043 QA round 1: on a phone the header's codename shows whole or
  // steps aside, never as a cut slot beside the machine.
  const phoneHeader = media("(max-width: 53rem), (max-height: 30rem) and (pointer: coarse)");
  const topline = identity.parentElement;
  const actions = topline?.querySelector<HTMLElement>(":scope > .conversation-header-actions");
  // Measured from the widest arrangement, so the choice never depends on the last one.
  actions?.classList.remove("labels-aside");
  topline?.classList.remove("actions-below");
  // A phone's actions are icons already, and the short header draws no host line to make room for.
  if (fitHostLine(identity, host, phoneHeader) || !topline || !actions || phoneHeader || media("(max-height: 30rem)")) return;
  // The words stay aside whenever the line is not whole, shown now or not: a pane that widens past the width where
  // CSS alone hides them must not bring them back.
  const worded = [...actions.querySelectorAll(".action-label")].some(label => label.getClientRects().length);
  actions.classList.add("labels-aside");
  if (worded && fitHostLine(identity, host, phoneHeader)) return;
  // Still not whole beside the icons. The actions take the row under the identity whenever that shows more of the
  // machine and codename, or as much of them in fewer rows (a model group that wraps beside the actions is rows).
  const where = host.querySelector<HTMLElement>(":scope > .host-where");
  const cost = (): { shown: number; height: number } => ({ shown: where?.clientWidth ?? 0, height: topline.getBoundingClientRect().height });
  const beside = cost();
  topline.classList.add("actions-below");
  fitHostLine(identity, host, phoneHeader);
  const below = cost();
  if (below.shown > beside.shown || (below.shown === beside.shown && below.height < beside.height - 0.5)) return;
  topline.classList.remove("actions-below");
  fitHostLine(identity, host, phoneHeader);
}

/** Fit the host line to the identity's present room. True when the whole line fits, with nothing stepped aside. */
function fitHostLine(identity: HTMLElement, host: HTMLElement, phoneHeader: boolean): boolean {
  // The room is the identity row less the avatar, not the host line's own
  // width: that line is sized to its content, so it shrinks once the machine
  // steps aside and would keep it aside for good.
  const avatar = identity.querySelector<HTMLElement>(":scope > .conversation-avatar");
  const style = getComputedStyle(identity);
  // On the narrowest phone the connection word shares the host line's row (styles.css, 22rem), so it takes room from it.
  const state = identity.querySelector<HTMLElement>("#conversation-connection");
  const stateBeside = state && !state.hidden && state.getBoundingClientRect().top > host.getBoundingClientRect().top - 2;
  const room = identity.clientWidth - parseFloat(style.paddingLeft || "0") - parseFloat(style.paddingRight || "0")
    - (avatar ? avatar.getBoundingClientRect().width + (parseFloat(style.columnGap) || 0) : 0)
    - (stateBeside ? state.getBoundingClientRect().width + (parseFloat(getComputedStyle(host.parentElement!).columnGap) || 0) : 0);
  // cas-d043 G02: the device in control, when another one is, keeps its place too.
  const control = host.querySelector<HTMLElement>("#conversation-control");
  const badge = host.querySelector<HTMLElement>(":scope > #conversation-cassy");
  // The harness name leads the host line (DESIGN.md Conversation header).
  const harness = host.querySelector<HTMLElement>(":scope > .conversation-model");
  // Measured whole: a label already stepped aside would read as no width and stay aside for good.
  host.classList.remove("badge-brief", "controls-wrap");
  const harnessWidth = harness?.getBoundingClientRect().width ?? 0;
  let modelRoom = harnessWidth > 1 ? harnessWidth + 8 : 0;
  const where = host.querySelector<HTMLElement>(":scope > .host-where");
  const machine = where?.querySelector<HTMLElement>(":scope > .host-machine");
  let fits = true;
  const fit = (): void => {
    const badgeWidth = badge
      ? badge.getBoundingClientRect().width + (parseFloat(getComputedStyle(badge).marginInlineStart) || 0)
      : 0;
    const hostRoom = room - badgeWidth - (control?.getBoundingClientRect().width ?? 0) - modelRoom;
    // A header with no room left still draws the machine, ellipsised, never a zero-width line.
    fits = fitMachineLine(where, room > 0 ? Math.max(hostRoom, 1) : hostRoom, phoneHeader);
  };
  fit();
  const whole = fits;
  const time = badge?.querySelector(".conversation-cassy-time");
  const brief = (): void => { host.classList.add("badge-brief"); fit(); };
  if (phoneHeader) {
    // A phone draws no model and keeps its time until the machine itself is cut short. The visible machine is the
    // line's width, not the machine's own: a machine beside a showing codename keeps its width and the line clips it.
    if (time && machine && where && Math.min(machine.clientWidth, where.clientWidth) + 1 < machine.scrollWidth) brief();
    return whole;
  }
  if (whole) return true;
  // The machine and codename outrank the loaded time and a row: the time steps aside (still heard) when that alone
  // lets the line fit, as it already has in a pane under 27rem (styles.css), so no width brings it back at the cost
  // of a row.
  if (time) {
    brief();
    if (fits) return false;
    host.classList.remove("badge-brief");
  }
  // Otherwise the model's pills or its plain label take their own line and never step aside, so the machine and
  // codename keep theirs; a label that stepped aside for the machine alone came back a few pixels wider and took
  // the codename's place. The time goes only if the line is still cut.
  if (modelRoom > 0) {
    host.classList.add("controls-wrap");
    modelRoom = 0;
    fit();
  }
  if (time && !fits) brief();
  return false;
}

/**
 * cas-0546: a conversation action that can't run says why instead of
 * vanishing. It stays focusable and in the tab order, is marked
 * aria-disabled, and is described by its reason, which a click or Enter also
 * shows; with no reason it is an ordinary button again.
 */
export function applyActionAvailability(button: HTMLButtonElement | null, note: HTMLElement | null, reason: string | undefined): void {
  if (!button) return;
  if (reason === undefined) {
    if (button.dataset.disabledReason === undefined) return;
    delete button.dataset.disabledReason;
    button.removeAttribute("aria-disabled");
    button.removeAttribute("aria-describedby");
    button.removeAttribute("title");
    if (note) note.textContent = "";
    return;
  }
  if (button.dataset.disabledReason === reason && note?.textContent === reason) return;
  button.dataset.disabledReason = reason;
  button.setAttribute("aria-disabled", "true");
  if (note?.id) button.setAttribute("aria-describedby", note.id);
  button.title = reason;
  if (note && note.textContent !== reason) note.textContent = reason;
}

/**
 * The open thread's stage: the visible slot the conversation mounts in
 * (cas-f285: no pane host or terminal surface beside it). An existing slot
 * is kept, so a heartbeat never remounts the thread.
 */
export function ensureConversationStage(grid: HTMLElement): HTMLElement {
  let slot = grid.querySelector<HTMLElement>(":scope > .conversation-thread-slot");
  if (!slot) {
    slot = grid.ownerDocument.createElement("div");
    slot.className = "conversation-mount conversation-thread-slot";
    slot.dataset.testid = "conversation-thread-slot";
    grid.replaceChildren(slot);
  }
  return slot;
}

/** The Raw output drawer's contents; main.ts mounts the transcript in its body. */
export function rawOutputDrawerMarkup(): string {
  return '<header class="raw-output-header"><div class="raw-output-heading"><h2 id="raw-output-title">Raw output</h2><p id="raw-output-subject" class="raw-output-subject"></p></div><button type="button" class="raw-output-close" aria-label="Close raw output">×</button></header><div class="raw-output-body"><p class="raw-output-empty" role="status" hidden></p></div>';
}

/** The regions an open conversation's shell holds; each keeps the id its updater reads. */
export interface ConversationRegions {
  readonly grid?: HTMLElement;
  readonly composer?: HTMLElement;
  readonly status?: HTMLElement;
  readonly attention?: HTMLElement;
}

/**
 * The conversation shell, with an open thread's regions in their slots: the
 * stage (the thread and its connection card), the composer, the
 * session's status and its attention.
 */
export function arrangeConversationShell(document: Document, model: ConversationShellModel, regions: ConversationRegions = {}): HTMLElement {
  const template = document.createElement("template"); template.innerHTML = conversationShellMarkup(model);
  const shell = template.content.firstElementChild as HTMLElement;
  if (model.selected) {
    if (regions.grid) shell.querySelector("#conversation-pane-slot")!.append(regions.grid);
    if (regions.composer) {
      dressComposer(regions.composer, model.supervisor, projectTitle(model.projectDir));
      syncEndedComposer(regions.composer, model.ended);
      shell.querySelector("#conversation-composer-slot")!.append(regions.composer);
    }
    if (regions.status) shell.querySelector("#conversation-status-slot")!.append(regions.status);
    if (regions.attention) { regions.attention.hidden = false; shell.querySelector("#conversation-attention-slot")!.append(regions.attention); }
  }
  return shell;
}

/**
 * Redraw everything in `current` except the elements in `kept` and the way down
 * to them; each maps to the element holding its place in `next`. They never
 * leave the page, so the iframes, scroll and focus inside them stay as they
 * are. The elements above them are kept too; their markup is the same in every
 * shell with an open thread.
 */
export function redrawAround(current: ParentNode, next: ParentNode, kept: ReadonlyMap<Element, Element>): void {
  const olds = [...kept.keys()], slots = [...kept.values()];
  const staying = [...current.children].filter((child) => olds.some((old) => child.contains(old)));
  for (const node of [...current.childNodes]) if (!staying.includes(node as Element)) node.remove();
  for (const node of [...next.childNodes]) {
    if (!slots.some((slot) => node.contains(slot))) { current.insertBefore(node, staying[0] ?? null); continue; }
    const path = staying.shift()!;
    if (!kept.has(path)) redrawAround(path, node as Element, kept);
  }
}

/* ---- Phone keyboard (cas-edc9) --------------------------------------------
 * The viewport meta asks the browser to resize the layout viewport when the
 * keyboard opens (interactive-widget=resizes-content), so 100dvh shrinks and
 * the shell — header, thread, composer — fits above the keys. A browser that
 * ignores the meta (iOS Safari, older Chrome) shrinks only the visual viewport
 * and then scrolls the page to reveal the focused field, pushing the header
 * and the thread tail above the top edge. The fallback below measures the
 * visual viewport, publishes its height as --keyboard-viewport-height (the
 * shell's height takes it over 100dvh), and scrolls the page back to the top
 * so the header stays where it is. */
export const KEYBOARD_VIEWPORT_PROPERTY = "--keyboard-viewport-height";

export interface VisualViewportLike {
  readonly height: number;
  readonly offsetTop: number;
  addEventListener(type: "resize" | "scroll", listener: () => void): void;
  removeEventListener(type: "resize" | "scroll", listener: () => void): void;
}

export interface KeyboardViewportWindow {
  readonly innerHeight: number;
  readonly visualViewport?: VisualViewportLike | null;
  readonly document: Document;
  scrollTo(x: number, y: number): void;
}

/**
 * The height the shell should take, or undefined when the layout viewport
 * already matches the visual one (no keyboard, or the meta was honoured and
 * 100dvh is right). A sub-pixel difference is not a keyboard.
 */
export function keyboardViewportHeight(innerHeight: number, visual: { height: number } | null | undefined): number | undefined {
  if (!visual || !(visual.height > 0)) return undefined;
  const height = Math.round(visual.height);
  return height < Math.round(innerHeight) - 1 ? height : undefined;
}

/** Publish (or clear) the shell height on the document root. */
export function applyKeyboardViewport(document: Document, height: number | undefined): void {
  const root = document.documentElement;
  if (height === undefined) root.style.removeProperty(KEYBOARD_VIEWPORT_PROPERTY);
  else root.style.setProperty(KEYBOARD_VIEWPORT_PROPERTY, `${height}px`);
}

/**
 * Keep the shell inside the visual viewport while the keyboard is up. Returns
 * a disposer; a window without visualViewport is left alone (the meta is the
 * only mechanism there).
 */
export function bindKeyboardViewport(window: KeyboardViewportWindow): () => void {
  const visual = window.visualViewport;
  if (!visual) return () => {};
  const sync = () => {
    applyKeyboardViewport(window.document, keyboardViewportHeight(window.innerHeight, visual));
    // The browser scrolled the page to reveal the field; the shell now fits, so put the header back.
    if (visual.offsetTop > 0) window.scrollTo(0, 0);
  };
  visual.addEventListener("resize", sync);
  visual.addEventListener("scroll", sync);
  sync();
  return () => { visual.removeEventListener("resize", sync); visual.removeEventListener("scroll", sync); applyKeyboardViewport(window.document, undefined); };
}

/** One factual terminal turn, using the browser's local clock and time zone. */
export function sessionEndSummary(ended: SessionEndOutcome): string {
  const at = new Date(ended.at);
  const time = Number.isFinite(at.getTime())
    ? at.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit", hour12: true, timeZoneName: "short" })
    : "an unknown time";
  const reason = ended.reason === "prompt_input_exit" || ended.reason === "exit" ? "/exit"
    : ended.reason === "unknown" ? "reason unknown" : ended.reason;
  const count = ended.workers_stopped.length;
  return `Supervisor and ${count} worker${count === 1 ? "" : "s"} stopped at ${time} · ${reason}`;
}

export const SESSION_ENDED_GUIDANCE = "This session ended. Choose New session to start or resume a supervisor.";

/** Preserve the draft while making a terminal destination impossible to send to. */
export function syncEndedComposer(root: ParentNode, ended: SessionEndOutcome | undefined): void {
  const send = root.querySelector<HTMLButtonElement>("#message-send");
  const status = root.querySelector<HTMLElement>("#message-status");
  if (send) send.disabled = Boolean(ended);
  if (status && ended) {
    status.hidden = false;
    status.dataset.sessionEnded = "true";
    status.textContent = SESSION_ENDED_GUIDANCE;
  } else if (status?.dataset.sessionEnded) {
    delete status.dataset.sessionEnded;
    status.textContent = "";
    status.hidden = true;
  }
}

/** A phone overflow action returns to its visible invoker after a sheet closes. */
export function focusConversationAction(document: Document, id: string): void {
  const button = document.getElementById(id);
  const more = document.getElementById("conversation-more");
  if (button?.closest(".conversation-more-menu") && more?.getClientRects().length && !button.getClientRects().length) more.focus();
  else button?.focus();
}
