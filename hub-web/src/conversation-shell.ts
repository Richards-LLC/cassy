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
  harness?: string;
  model?: string;
  effort?: string;
  controls?: { model: boolean; usage: boolean; usageText: string };
  connectionLabel?: string;
  selected: boolean;
  loaded: boolean;
  paired: boolean;
  searchQuery?: string;
  keyboardHint?: boolean;
  launch?: "ready" | "grant";
  explorerHref?: string | null;
}

export function newSessionButtonMarkup(launch: ConversationShellModel["launch"]): string {
  if (!launch) return "";
  return `<button id="new-session-toggle" class="new-session-toggle" type="button" aria-haspopup="dialog"${launch === "grant" ? ' data-launch-grant="true"' : ""}><span aria-hidden="true">+</span> New session</button>`;
}

export const CONVERSATION_SEARCH_LABEL = "Search conversations";
export const CONVERSATION_SEARCH_PLACEHOLDER = "Search conversations (Ctrl K)";
export const CONVERSATION_SEARCH_PLACEHOLDER_TOUCH = "Search conversations";
export const KEYBOARD_HINT_MEDIA_QUERY = "(any-pointer: fine) and (min-width: 500px)";

type PlatformNavigator = { readonly platform?: string; readonly userAgentData?: { readonly platform?: string } };

export function applePlatform(nav: PlatformNavigator | undefined = typeof navigator === "undefined" ? undefined : navigator as PlatformNavigator): boolean {
  return /mac|iphone|ipad|ipod/i.test(nav?.userAgentData?.platform || nav?.platform || "");
}

export function paletteShortcutLabel(apple = applePlatform()): string {
  return apple ? "⌘K" : "Ctrl K";
}

export function conversationSearchPlaceholder(keyboardHint: boolean, shortcut = paletteShortcutLabel()): string {
  if (!keyboardHint) return CONVERSATION_SEARCH_PLACEHOLDER_TOUCH;
  return shortcut === "Ctrl K" ? CONVERSATION_SEARCH_PLACEHOLDER : `${CONVERSATION_SEARCH_LABEL} (${shortcut})`;
}

export const SKIP_TO_CONVERSATION = '<button id="skip-to-conversation" class="skip-link" type="button">Skip to the conversation</button>';

export function conversationSearchMarkup(query = "", keyboardHint = true): string {
  return `<div class="conversation-search" role="search"><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true" focusable="false"><circle cx="8.5" cy="8.5" r="5.5"/><path d="M13 13l4 4"/></svg><input id="conversation-search" type="search" aria-label="${CONVERSATION_SEARCH_LABEL}" aria-controls="conversation-list" aria-keyshortcuts="Control+K Meta+K" placeholder="${conversationSearchPlaceholder(keyboardHint)}" autocomplete="off" spellcheck="false" enterkeyhint="go" value="${escapeHtml(query)}"></div>`;
}

export function conversationNoMatchText(query: string): string {
  return `No conversation matches “${query.trim()}”. Search looks at project, machine and supervisor names.`;
}

export const composeFabMarkup = '<button id="compose-fab" class="compose-fab" type="button" aria-label="Write to a supervisor"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M12 5v14M5 12h14"/></svg><span class="compose-fab-label">Write to a supervisor</span></button>';

const HOST_OS = /^(.*\S)(\s·\s(?:macOS|Linux|Windows|FreeBSD|OpenBSD|NetBSD|ChromeOS|iPadOS|iOS|Android|Ubuntu|Debian|Fedora|WSL))$/i;

export function hostMarkup(host: string): string {
  const match = HOST_OS.exec(host);
  return match ? `${escapeHtml(match[1])}<span class="host-os">${escapeHtml(match[2])}</span>` : escapeHtml(host);
}

const CONVERSATION_ATTENTION_BUTTON = `<button id="conversation-attention" class="conversation-attention" type="button" aria-haspopup="dialog" hidden><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M10 3.2 18 17H2z"/><path d="M10 8.5v3.6"/><path d="M10 14.6v.1"/></svg><span class="action-label">Attention</span><span class="conversation-attention-count" data-testid="conversation-attention-count"></span></button>`;

export function conversationAttentionBadge(count: number): { hidden: boolean; text: string; label: string } {
  return { hidden: count < 1, text: String(count), label: `Attention: ${count} item${count === 1 ? "" : "s"} for this session` };
}

const SHOW_WORK_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M4 7h2M4 12h2M4 17h2M9 7h11M9 12h11M9 17h7"/></svg>';
const RAW_OUTPUT_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M12 15h5"/></svg>';
const INTERRUPT_ICON = '<svg class="action-icon" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" focusable="false"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>';

export function interruptLabel(project: string | undefined): string {
  return project ? `Interrupt the ${project} supervisor` : "Interrupt the supervisor";
}

export function conversationActionsMarkup(project: string | undefined, rows?: { model?: string; usage?: string }): string {
  return `<span class="conversation-header-actions" data-testid="conversation-header-actions"><button id="conversation-raw-output" class="conversation-action btn btn-secondary" type="button" aria-haspopup="dialog" aria-expanded="false" aria-label="Raw output">${RAW_OUTPUT_ICON}<span class="action-label">Raw output</span></button><button id="conversation-interrupt" class="conversation-action btn btn-destructive" type="button" aria-label="${escapeHtml(interruptLabel(project))}">${INTERRUPT_ICON}<span class="action-label">Interrupt</span></button><button id="conversation-more" class="conversation-action conversation-more-toggle btn btn-secondary btn-icon" type="button" ${menuButtonAttributes} aria-controls="conversation-more-menu" aria-label="More conversation actions">⋯<span class="conversation-more-count" hidden></span></button><span id="conversation-more-menu" class="conversation-more-menu" popover="auto" role="group" aria-label="Conversation actions">${controlRowMarkup("model", "Model", rows?.model)}${controlRowMarkup("usage", "Usage", rows?.usage)}<button id="conversation-commands" class="conversation-action btn btn-secondary btn-icon" type="button" aria-label="Supervisor commands" ${menuButtonAttributes} aria-controls="supervisor-command-palette"><svg class="action-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="2" y="4" width="16" height="12" rx="2"/><path d="M5 8h1m3 0h1m3 0h1M5 11h1m3 0h1m3 0h1M6 14h8"/></svg><span class="action-label">Commands</span></button><button id="conversation-show-work" class="conversation-action btn btn-secondary" type="button" aria-pressed="false" aria-label="Show work">${SHOW_WORK_ICON}<span class="action-label">Show work</span></button>${CONVERSATION_ATTENTION_BUTTON}<button id="conversation-fleet" class="conversation-fleet conversation-action btn btn-secondary" type="button" aria-haspopup="dialog" aria-expanded="false" aria-label="Tasks &amp; progress">Tasks &amp; progress</button></span><span id="conversation-show-work-reason" hidden></span><span id="conversation-raw-output-reason" hidden></span><span id="conversation-interrupt-reason" hidden></span></span>`;
}

function controlRowMarkup(kind: "model" | "usage", name: string, value: string | undefined): string {
  return value === undefined ? "" : `<button id="conversation-${kind}-row" class="conversation-action conversation-control-row btn btn-secondary" type="button" aria-label="${escapeHtml(`${name}: ${value}`)}" aria-controls="supervisor-controls-panel"><span class="action-label">${name}</span><span class="control-value">${escapeHtml(value)}</span><span class="control-chevron" aria-hidden="true">›</span></button>`;
}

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
  const project = projectTitle(model.projectDir);
  const supervisor = model.supervisor || "Supervisor unavailable";
  const title = project ?? supervisor;
  return `<header class="conversation-heading thead" data-testid="conversation-heading"><div class="conversation-topline"><button id="conversation-back" type="button"><span class="back-glyph" aria-hidden="true">‹</span><span class="back-label sr-only"> Conversations</span></button>${cloudBrand()}<div class="conversation-identity" data-testid="conversation-identity">${providerAvatarMarkup({ harness: model.harness, fallback: machineMonogram(host || model.supervisor || "?"), className: "conversation-avatar" })}<div class="id"><div class="conversation-title-line"><h1><b title="${escapeHtml(title)}"${project ? "" : ' class="codename"'}>${escapeHtml(title)}</b></h1><span id="conversation-connection" class="conversation-state status-chip" role="status" aria-label="Connection"${model.ended || model.connectionLabel ? "" : " hidden"}>${escapeHtml(model.ended ? "Ended" : model.connectionLabel ?? "")}</span></div><span class="conversation-host">${modelControlsMarkup(model)}<span class="host-where" title="${escapeHtml(project ? [host, supervisor].filter(Boolean).join(" · ") : host)}">${project ? `${host ? `<span class="host-machine" data-testid="host-machine">${hostMarkup(host)}</span><span class="host-sep"> · </span>` : ""}<span class="codename" data-testid="codename">${escapeHtml(supervisor)}</span>` : `<span class="host-machine" data-testid="host-machine">${hostMarkup(host)}</span>`}</span></span></div></div>${conversationActionsMarkup(project, controlRows(model))}</div></header>`;
}

export const ATTACH_SUPPORTED = true;
export const composerClipMarkup = `<button type="button" id="message-attach" class="composer-clip btn btn-secondary btn-icon btn-lg" title="Attach files" aria-label="Attach files"><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M14.8 9.1l-5 5a3.2 3.2 0 01-4.6-4.6l6-6a2.1 2.1 0 013 3l-6 6a1 1 0 01-1.4-1.4l5.3-5.3"/></svg></button>`;
const SEND_GLYPH = '<svg class="send-glyph" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true" focusable="false"><path d="M2.4 9.1l14.3-6.4c.7-.3 1.4.4 1.1 1.1l-6.4 14.3c-.3.7-1.4.6-1.5-.2l-.8-5.3-5.3-.8c-.8-.1-.9-1.2-.2-1.5z"/></svg>';

export function dressComposer(composer: HTMLElement, supervisor?: string, project?: string): void {
  composer.classList.add("conversation-composer");
  composer.dataset.testid = "conversation-composer";
  const heading = composer.querySelector("h2");
  if (heading) { heading.textContent = "Your message"; heading.classList.add("sr-only"); }
  const input = composer.querySelector("textarea");
  if (input) {
    input.dataset.placeholders = JSON.stringify(composerPlaceholders(project));
    fitComposerPlaceholder(input);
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

export function composerPlaceholders(project?: string): string[] {
  const name = project?.trim();
  return name ? [`Message the ${name} supervisor`, COMPOSER_ROLE_PLACEHOLDER] : [COMPOSER_ROLE_PLACEHOLDER];
}

export const COMPOSER_ROLE_PLACEHOLDER = "Message the supervisor";

export function composerPlaceholder(project?: string): string {
  return composerPlaceholders(project)[0];
}

export function fittingPlaceholder(candidates: readonly string[], available: number, measure: (text: string) => number): string {
  return candidates.find((text) => measure(text) <= available) ?? candidates[candidates.length - 1];
}

export function fitComposerPlaceholder(field: HTMLTextAreaElement): void {
  if (field.readOnly) return;
  let candidates: string[];
  try { candidates = JSON.parse(field.dataset.placeholders ?? "[]") as string[]; } catch { return; }
  if (!candidates.length) return;
  const document = field.ownerDocument;
  const view = document.defaultView;
  const current = field.dataset.restingPlaceholder ?? field.placeholder;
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

const UNPAIRED_LEAD = "Pair a machine to start your first conversation.";

export function conversationEmptyText(catalogLoaded: boolean, machineCount: number): string {
  return !catalogLoaded ? "Loading paired machines…" : machineCount === 0 ? `${UNPAIRED_LEAD} Got a pairing link from whoever runs it? Open it on this device.` : "No live supervisors listed. Start one with New session.";
}

export interface MachineCatalogProgress {
  catalogReceived: boolean;
  phase: string | undefined;
  browserBlocked?: boolean;
}

export type ConversationListState = { readonly kind: "loading" } | { readonly kind: "text"; readonly text: string };

export function conversationListState(storageLoaded: boolean, machines: readonly MachineCatalogProgress[]): ConversationListState {
  if (!storageLoaded) return { kind: "loading" };
  if (machines.length === 0) return { kind: "text", text: conversationEmptyText(true, 0) };
  const unanswered = machines.filter((machine) => !machine.catalogReceived);
  if (unanswered.some((machine) => machine.phase !== "failed" && machine.phase !== "backoff")) return { kind: "loading" };
  if (unanswered.length === machines.length && unanswered.every((machine) => machine.browserBlocked)) return { kind: "text", text: "This browser is blocking its connection to your paired machines." };
  if (unanswered.length === machines.length) return { kind: "text", text: "Can't reach your paired machines yet. Cassy keeps retrying; check that the machines are awake and on your network." };
  return { kind: "text", text: conversationEmptyText(true, machines.length) };
}

export function conversationSkeletonMarkup(): string {
  const row = '<span class="conversation-skeleton-row" aria-hidden="true"><span class="conversation-skeleton-avatar"></span><span class="conversation-skeleton-lines"><span></span><span></span></span></span>';
  return `<div class="conversation-skeleton"><span class="sr-only">Loading your conversations…</span>${row}${row}${row}</div>`;
}

export function contextSheetWhere(model: Pick<ConversationShellModel, "projectDir" | "supervisor" | "host">): string {
  const title = projectTitle(model.projectDir) ?? model.supervisor ?? "";
  const machine = (model.host || "").replace(HOST_OS, "$1");
  return [title, machine].filter(Boolean).join(" on ");
}

function contextRailMarkup(selected: boolean, projectExplorerHref: string | null = null): string {
  const sections = selected
    ? `<section class="context-section" data-section="progress" aria-labelledby="context-progress-heading" hidden><h2 id="context-progress-heading">Tasks &amp; progress</h2><section data-section="waiting" aria-labelledby="context-waiting-heading" hidden><h3 id="context-waiting-heading">Waiting on you</h3><ul class="context-list context-waiting" data-testid="context-waiting"></ul></section>${projectExplorerHref ? projectExplorerLinkMarkup(projectExplorerHref) : ""}<p class="status-stale" role="status" aria-label="Status freshness" hidden></p><div id="conversation-status-slot"></div></section>`
      + '<section class="context-section" data-section="attachments" aria-labelledby="context-attachments-heading" hidden><h2 id="context-attachments-heading">Attachments</h2><ul class="context-list context-attachments"></ul></section>'
      + '<section class="context-section" data-section="attention" hidden><div id="conversation-attention-slot"></div></section>'
    : "";
  const close = selected ? '<button class="context-sheet-close" type="button" aria-label="Close attention">×</button>' : "";
  return `<aside class="conversation-context" data-testid="conversation-context" aria-label="Conversation context" data-open="false" aria-hidden="true">${close}${sections}</aside>`;
}

export const appearanceButtonMarkup = (shortcut = paletteShortcutLabel()): string => `<button id="command-palette-toggle" class="icon-button" type="button" aria-label="Appearance &amp; commands" title="Appearance &amp; commands (${shortcut} twice)"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/></svg></button>`;

const GUIDE_BUTTON = '<button id="guide-toggle" type="button" class="icon-button" aria-label="Project directory" title="Project directory" aria-haspopup="dialog"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M5 4h11a3 3 0 0 1 3 3v13H8a3 3 0 0 1-3-3z"/><path d="M5 17a3 3 0 0 1 3-3h11M9 8h6"/></svg></button>';

export function conversationShellMarkup(model: ConversationShellModel): string {
  const networkHelp = '<p id="network-access-help" class="compatibility-warning" role="status" hidden></p>';
  const welcomePairs = !model.selected && model.loaded && !model.paired;
  return `<div class="conversation-shell${model.selected ? " thread-open" : ""}${welcomePairs ? " welcome-pairs" : ""}" data-testid="conversation-shell">
    <aside class="conversation-sidebar" aria-label="Supervisor conversations">
      <header class="conversation-list-heading" data-testid="conversation-list-heading"><div class="conversation-list-top">${model.explorerHref === undefined ? cloudBrand() : cloudBrandSwitcher() + appSwitcherMarkup(model.explorerHref)}<span class="conversation-list-tools"><button id="accounts-toggle" type="button" class="icon-button" aria-label="Accounts" title="Accounts" aria-haspopup="dialog"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true" focusable="false"><circle cx="9" cy="8" r="3"/><path d="M3 21v-3a6 6 0 0 1 12 0v3M16 5a3 3 0 0 1 0 6M18 14a5 5 0 0 1 3 4v3"/></svg></button>${model.paired ? GUIDE_BUTTON : ""}${model.paired ? fireworkButtonMarkup() : ""}${appearanceButtonMarkup()}</span></div><div class="conversation-list-title">${model.selected ? "<h2>Conversations</h2>" : "<h1>Conversations</h1>"}${model.launch ? `<span class="conversation-list-actions">${newSessionButtonMarkup(model.launch)}</span>` : ""}</div><div id="theme-chip" class="theme-chip" data-testid="theme-chip" hidden></div>${model.paired ? `<div class="conversation-search-row">${conversationSearchMarkup(model.searchQuery, model.keyboardHint ?? true)}<div id="conversation-filters" class="conversation-filters" hidden></div></div>` : ""}${model.selected ? SKIP_TO_CONVERSATION : ""}</header>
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

export const MACHINE_KEEP_CH = 16;
export const CODENAME_KEEP_CH = 8;

export function fitMachineLine(line: HTMLElement | null | undefined, available: number, wholeCodename = false): boolean {
  if (!line) return true;
  line.classList.remove("os-dropped", "codename-squeezed", "machine-long", "machine-squeezed");
  const codename = line.querySelector<HTMLElement>(":scope > .codename");
  const machine = line.querySelector<HTMLElement>(":scope > .host-machine, :scope > .proj2-machine");
  const os = machine?.querySelector<HTMLElement>(".host-os");
  os?.classList.remove("sr-only");
  if (!codename || !machine || !(available > 0)) return !machine || machine.scrollWidth <= available;
  const ch = parseFloat(getComputedStyle(codename).fontSize) * 0.6;
  const separator = line.querySelector<HTMLElement>(":scope > .host-sep, :scope > .proj2-sep");
  const gap = separator?.getBoundingClientRect().width || 3 * ch;
  if (machine.scrollWidth + gap + codename.scrollWidth <= available - 2) return true;
  os?.classList.add("sr-only");
  if (machine.scrollWidth > MACHINE_KEEP_CH * ch) line.classList.add("machine-long");
  const codenameNeeds = wholeCodename ? codename.scrollWidth : Math.min(codename.scrollWidth, CODENAME_KEEP_CH * ch);
  if (machine.scrollWidth + gap + codenameNeeds > available - 2) line.classList.add("codename-squeezed");
  return false;
}

export function loadedBadgeContent(doc: Document, parts: { version: string; time: string }): (Node | string)[] {
  const spoken = (words: string): HTMLElement => { const span = doc.createElement("span"); span.className = "sr-only"; span.textContent = words; return span; };
  const time = doc.createElement("span");
  time.className = "conversation-cassy-time";
  time.append(" · ", spoken("loaded "), parts.time, spoken(" ET"));
  return [spoken("cassy "), parts.version, time];
}

export function fitConversationHost(root: ParentNode): void {
  const thread = root.querySelector<HTMLElement>(".conversation-reading");
  const top = thread?.scrollTop;
  measureConversationHost(root);
  if (thread && top !== undefined && thread.scrollTop !== top) thread.scrollTop = top;
  watchConversationPane(root);
}

const fittedPaneWidths = new WeakMap<HTMLElement, number>();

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
  const phoneHeader = media("(max-width: 53rem), (max-height: 30rem) and (pointer: coarse)");
  const topline = identity.parentElement;
  const actions = topline?.querySelector<HTMLElement>(":scope > .conversation-header-actions");
  actions?.classList.remove("labels-aside");
  topline?.classList.remove("actions-below");
  if (fitHostLine(identity, host, phoneHeader) || !topline || !actions || phoneHeader || media("(max-height: 30rem)")) return;
  const worded = [...actions.querySelectorAll(".action-label")].some(label => label.getClientRects().length);
  actions.classList.add("labels-aside");
  if (worded && fitHostLine(identity, host, phoneHeader)) return;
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

function fitHostLine(identity: HTMLElement, host: HTMLElement, phoneHeader: boolean): boolean {
  const avatar = identity.querySelector<HTMLElement>(":scope > .conversation-avatar");
  const style = getComputedStyle(identity);
  const state = identity.querySelector<HTMLElement>("#conversation-connection");
  const stateBeside = state && !state.hidden && state.getBoundingClientRect().top > host.getBoundingClientRect().top - 2;
  const room = identity.clientWidth - parseFloat(style.paddingLeft || "0") - parseFloat(style.paddingRight || "0")
    - (avatar ? avatar.getBoundingClientRect().width + (parseFloat(style.columnGap) || 0) : 0)
    - (stateBeside ? state.getBoundingClientRect().width + (parseFloat(getComputedStyle(host.parentElement!).columnGap) || 0) : 0);
  const control = host.querySelector<HTMLElement>("#conversation-control");
  const badge = host.querySelector<HTMLElement>(":scope > #conversation-cassy");
  const harness = host.querySelector<HTMLElement>(":scope > .conversation-model");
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
    fits = fitMachineLine(where, room > 0 ? Math.max(hostRoom, 1) : hostRoom, phoneHeader);
  };
  fit();
  const whole = fits;
  const time = badge?.querySelector(".conversation-cassy-time");
  const brief = (): void => { host.classList.add("badge-brief"); fit(); };
  if (phoneHeader) {
    if (time && machine && where && Math.min(machine.clientWidth, where.clientWidth) + 1 < machine.scrollWidth) brief();
    return whole;
  }
  if (whole) return true;
  if (time) {
    brief();
    if (fits) return false;
    host.classList.remove("badge-brief");
  }
  if (modelRoom > 0) {
    host.classList.add("controls-wrap");
    modelRoom = 0;
    fit();
  }
  if (time && !fits) brief();
  return false;
}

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

export function rawOutputDrawerMarkup(): string {
  return '<header class="raw-output-header"><div class="raw-output-heading"><h2 id="raw-output-title">Raw output</h2><p id="raw-output-subject" class="raw-output-subject"></p></div><button type="button" class="raw-output-close" aria-label="Close raw output">×</button></header><div class="raw-output-body"><p class="raw-output-empty" role="status" hidden></p></div>';
}

export interface ConversationRegions {
  readonly grid?: HTMLElement;
  readonly composer?: HTMLElement;
  readonly status?: HTMLElement;
  readonly attention?: HTMLElement;
}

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

/* ---- Phone keyboard --------------------------------------------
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

export function keyboardViewportHeight(innerHeight: number, visual: { height: number } | null | undefined): number | undefined {
  if (!visual || !(visual.height > 0)) return undefined;
  const height = Math.round(visual.height);
  return height < Math.round(innerHeight) - 1 ? height : undefined;
}

export function applyKeyboardViewport(document: Document, height: number | undefined): void {
  const root = document.documentElement;
  if (height === undefined) root.style.removeProperty(KEYBOARD_VIEWPORT_PROPERTY);
  else root.style.setProperty(KEYBOARD_VIEWPORT_PROPERTY, `${height}px`);
}

export function bindKeyboardViewport(window: KeyboardViewportWindow): () => void {
  const visual = window.visualViewport;
  if (!visual) return () => {};
  const sync = () => {
    applyKeyboardViewport(window.document, keyboardViewportHeight(window.innerHeight, visual));
    if (visual.offsetTop > 0) window.scrollTo(0, 0);
  };
  visual.addEventListener("resize", sync);
  visual.addEventListener("scroll", sync);
  sync();
  return () => { visual.removeEventListener("resize", sync); visual.removeEventListener("scroll", sync); applyKeyboardViewport(window.document, undefined); };
}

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

export function focusConversationAction(document: Document, id: string): void {
  const button = document.getElementById(id);
  const more = document.getElementById("conversation-more");
  if (button?.closest(".conversation-more-menu") && more?.getClientRects().length && !button.getClientRects().length) more.focus();
  else button?.focus();
}
