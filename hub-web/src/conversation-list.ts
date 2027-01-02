import { html, setHtml } from "./html";
import { emojiMarkup } from "./emoji-text";
import type { ProjectCrown, SessionEndOutcome, SupervisorBuildBadge } from "./types";
import { crownCountdown, crownCountdownMarkup, crownMarkup } from "./project-crown";
import { escapeHtml, projectTitle } from "./cloud-brand";
import { joinSpoken } from "./spoken-names";
import { machineMonogram } from "./machine-accent";
import { plainTextMarkdown } from "./markdown-renderer";
import { providerAvatarMarkup } from "./provider-mark";
import { cassyLoadedBadge, supervisorVersion } from "./machine-version";
import type { BuildWord } from "./project-lanes";
import { canReloadNow, confirmText, reloadWaitNode, type CommandReceipt } from "./supervisor-commands";
import type { CommandEntry } from "./supervisor-control-model";
import type { ProjectStatusLine } from "./progress-model";

export interface ConversationRow {
  ended?: SessionEndOutcome;
  dismissed?: boolean;
  key: string;
  machineId: string;
  session: string;
  supervisor: string;
  projectDir?: string;
  host: string;
  freshness: string;
  connection: string;
  when?: string;
  whenSpoken?: string;
  preview?: string;
  draft?: string;
  activityLine?: string;
  unreachable?: boolean;
  interrupted?: boolean;
  attention: number;
  unread?: number;
  selected: boolean;
  activityAt?: number;
  startedAt?: number;
  harness?: "claude" | "codex" | "grok" | "agy" | "opencode";
  account_email?: string;
  supervisor_route?: "gateway";
  project?: string;
  projectName?: string;
  machine_online?: boolean;
  mcp_version?: string;
  mcp_loaded_at?: string;
  installed_version?: string;
  installed_at?: string;
  mcp_reload_needed?: boolean;
  supervisor_build?: SupervisorBuildBadge;
  lead?: HTMLElement;
  buildWord?: BuildWord;
  machineOff?: boolean;
  reloadReceipt?: CommandReceipt;
  queuedReloadReason?: string;
  queuedReloadRequiresRestart?: boolean;
  reloadPending?: boolean;
  reloadUnavailable?: string;
  reloadCommand?: CommandEntry;
  workerCount?: number;
  needsYou?: boolean;
  operatorReason?: string;
  supervisorState?: "working" | "idle" | "needs-you" | "offline";
  standby?: boolean;
  group?: { key: string; label: string; size: number; first: boolean; active: boolean };
  birth?: string;
  finish?: (row: ConversationRow) => void;
  finishReceipt?: CommandReceipt;
  canEnd?: boolean;
  operatorQuestion?: string;
  statusLine?: ProjectStatusLine;
  showCodename?: boolean;
  showSupervisorName?: boolean;
  crown?: ProjectCrown;
  crownHeld?: ProjectCrown;
  canBestow?: ProjectCrown;
}

export function mostRecentConversation<T extends ConversationRow>(rows: readonly T[]): T | undefined {
  const anyActivity = rows.some((row) => row.activityAt !== undefined);
  const rank = (row: T) => anyActivity ? Math.floor((row.activityAt ?? -Infinity) / 60_000) : row.startedAt ?? -Infinity;
  return rows.reduce<T | undefined>((best, row) => {
    if (rank(row) === -Infinity) return best;
    if (!best || rank(row) > rank(best) || (anyActivity && rank(row) === rank(best) && row.key.localeCompare(best.key) < 0)) return row;
    return best;
  }, undefined);
}

export function groupConversationRows<T extends ConversationRow>(rows: readonly T[]): T[] {
  const groupKey = (row: T): string => `${row.machineId}\u0000${row.projectDir ?? `session:${row.session}`}`;
  const members = new Map<string, T[]>();
  for (const row of rows) {
    const key = groupKey(row);
    members.set(key, [...(members.get(key) ?? []), row]);
  }
  const out: T[] = [];
  const placed = new Set<string>();
  for (const row of rows) {
    const key = groupKey(row);
    if (placed.has(key)) continue;
    placed.add(key);
    const group = members.get(key)!;
    if (group.length < 2) { out.push({ ...row, group: undefined }); continue; }
    const anyActivity = group.some((member) => member.activityAt !== undefined);
    const rank = (member: T): number => (anyActivity ? member.activityAt : member.startedAt) ?? -Infinity;
    const ordered = [...group].sort((a, b) => rank(b) - rank(a));
    const recent = mostRecentConversation(group);
    const label = `${rowProjectName(row) ?? row.supervisor} · ${group.length} conversations on ${machineName(row.host)}`;
    ordered.forEach((member, index) => out.push({ ...member, showCodename: true, group: { key, label, size: group.length, first: index === 0, active: member === recent && rank(member) !== -Infinity } }));
  }
  return out;
}

export function plainActivity(label: string | undefined): string | undefined {
  if (!label) return undefined;
  const [from, to] = label.split(" → ").map((part) => part.trim());
  if (!from || !to) return label;
  if (from === "supervisor" && to === "Commander") return "Wrote to you";
  if (from === "Commander") return "You wrote to it";
  if (from === "supervisor" && to === "supervisor") return "Typed at its terminal";
  if (from === "supervisor") return `Messaged ${to}`;
  if (from === "lifecycle-wake" || from.endsWith("-wake")) return "Woken up";
  if (to === "supervisor") return `Heard from ${from}`;
  return `${from} to ${to}`;
}

export function activityTime(at: number, now: number = Date.now()): { short: string; spoken: string } {
  const elapsed = Math.max(0, now - at);
  const unit = (count: number, word: string) => `${count} ${word}${count === 1 ? "" : "s"} ago`;
  if (elapsed < 60_000) return { short: "now", spoken: "just now" };
  if (elapsed < 3_600_000) { const minutes = Math.floor(elapsed / 60_000); return { short: `${minutes}m`, spoken: unit(minutes, "minute") }; }
  if (elapsed < 86_400_000) { const hours = Math.floor(elapsed / 3_600_000); return { short: `${hours}h`, spoken: unit(hours, "hour") }; }
  const days = Math.floor(elapsed / 86_400_000);
  return { short: `${days}d`, spoken: unit(days, "day") };
}

export function machineActivityAt(
  stamp: number,
  lead: number | undefined,
  seen: { stamp: number; seen: number } | undefined,
  now: number,
): { at: number; seen?: { stamp: number; seen: number } } {
  if (lead !== undefined) return { at: Math.min(stamp - lead, now) };
  if (seen?.stamp === stamp) return { at: seen.seen, seen };
  if (stamp <= now) return { at: stamp };
  return { at: now, seen: { stamp, seen: now } };
}

export const CONVERSATION_PREVIEW_MAX_CHARS = 160;

export function truncateConversationPreview(text: string): string {
  const characters = Array.from(text);
  if (characters.length <= CONVERSATION_PREVIEW_MAX_CHARS) return text;
  return `${characters.slice(0, CONVERSATION_PREVIEW_MAX_CHARS - 1).join("").trimEnd()}…`;
}

export function machineName(host: string): string {
  const name = host.split(" · ")[0]?.trim();
  return name || host.trim();
}

export function rowProjectName(row: Pick<ConversationRow, "projectDir" | "project" | "projectName">): string | undefined {
  return row.projectName?.trim() || projectTitle(row.projectDir) || row.project?.trim() || undefined;
}

export function conversationSearchText(row: Pick<ConversationRow, "projectDir" | "project" | "projectName" | "host" | "supervisor">): string {
  return `${rowProjectName(row) ?? ""} ${row.project ?? ""} ${row.host} ${row.supervisor}`.toLocaleLowerCase();
}

export function filterConversationRows<T extends Pick<ConversationRow, "projectDir" | "project" | "projectName" | "host" | "supervisor">>(rows: readonly T[], query: string): T[] {
  const words = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [...rows];
  return rows.filter((row) => { const text = conversationSearchText(row); return words.every((word) => text.includes(word)); });
}

export function conversationRowSpokenName(row: ConversationRow): string {
  const project = rowProjectName(row);
  const fallback = row.group ? row.activityLine || row.connection : row.connection;
  const preview = truncateConversationPreview(plainTextMarkdown(rowPreviewText(row, fallback)));
  const unread = row.unread ?? 0;
  return joinSpoken([
    `${project ?? row.supervisor} on ${machineName(row.host)}`,
    project ? row.supervisor : undefined,
    row.harness,
    row.supervisor_route === "gateway" ? "through the home gateway" : undefined,
    row.account_email?.trim(),
    rowVersion(row)?.description,
    row.buildWord?.text,
    row.supervisorState === "needs-you" ? "needs you" : row.supervisorState,
    row.crownHeld ? "crown holder" : undefined,
    row.crownHeld ? crownCountdownText(row.crownHeld) : undefined,
    row.group?.active ? "most recent" : undefined,
    preview,
    row.when ? row.whenSpoken ?? row.when : undefined,
    unread > 0 ? `${unread} unread` : undefined,
    row.attention > 0 ? (row.attention === 1 ? "waiting for you" : `${row.attention} waiting for you`) : undefined,
  ]);
}

function crownCountdownText(crown: ProjectCrown): string | undefined {
  const countdown = crownCountdown(crown);
  return countdown.state === "quiet" ? undefined : countdown.text;
}

function canShowBuild(row: ConversationRow): boolean {
  return !row.ended && !row.unreachable && row.machine_online !== false && row.supervisorState !== "offline";
}

function rowVersion(row: ConversationRow) {
  return canShowBuild(row) ? supervisorVersion(row.mcp_version, row.installed_version) : undefined;
}

function rowPreviewText(row: ConversationRow, fallback: string): string {
  if (row.ended) {
    const stopped = row.ended.workers_stopped.length;
    const stoppedText = stopped ? ` · ${stopped} worker${stopped === 1 ? "" : "s"} stopped` : "";
    const aliveText = row.ended.orphans.length ? ` · Still alive: ${row.ended.orphans.join(", ")}` : "";
    return `Ended${stoppedText}${aliveText}`;
  }
  if (row.unreachable || row.interrupted) return row.connection;
  const draft = row.draft?.trim();
  if (draft && !row.selected) return `Draft: ${draft}`;
  return row.preview || fallback;
}

export function conversationRowMarkup(row: ConversationRow): string {
  const waiting = !row.ended && row.attention > 0;
  const unread = row.unread ?? 0;
  const draft = row.draft?.trim() && !row.selected;
  const outage = !row.ended && !row.unreachable && !row.interrupted && row.machine_online === false && !row.machineOff;
  const note = outage ? row.connection : row.ended || row.unreachable || row.interrupted || draft ? truncateConversationPreview(plainTextMarkdown(rowPreviewText(row, row.connection))) : "";
  const time = row.when
    ? `<span class="conversation-when${waiting ? " hot" : ""}" data-testid="conversation-when" title="${escapeHtml(row.freshness)}"${row.whenSpoken ? ' aria-hidden="true"' : ""}>${escapeHtml(row.when)}</span>`
    : "";
  const spoken = row.when && row.whenSpoken ? `<span class="sr-only">, ${escapeHtml(row.whenSpoken)}</span>` : "";
  const count = unread > 0 ? `<span class="conversation-unread" aria-label="${unread} unread">${unread}</span>` : "";
  const flag = waiting ? `<span class="conversation-flag" role="img" aria-label="${row.attention === 1 ? "Waiting for you" : `${row.attention} waiting for you`}"></span>` : "";
  const marks = count || flag ? `<span class="conversation-marks">${count}${flag}</span>` : "";
  const word = row.standby ? `<span class="conversation-standby" title="Workers stopped; resume to bring them back">Standby</span>`
    : waiting ? `<span class="conversation-word ask" data-testid="conversation-word">needs you</span>`
    : row.buildWord ? `<span class="conversation-word" data-testid="conversation-word" data-build-state="${row.buildWord.state}"${row.buildWord.version ? ` data-build-version="${escapeHtml(row.buildWord.version)}"` : ""}>${escapeHtml(row.buildWord.text)}</span>` : "";
  const loaded = canShowBuild(row) && !row.buildWord ? cassyLoadedBadge(row.supervisor_build?.version ?? row.mcp_version, row.mcp_loaded_at) : undefined;
  const mark = row.showCodename && row.group ? `<span class="conversation-session-slot"${row.group.active ? "" : ' aria-hidden="true"'}><span class="conversation-session-mark" data-testid="conversation-session-mark">Most recent</span></span>` : "";
  const name = row.supervisor.trim();
  const hasName = name && name.toLowerCase() !== "supervisor";
  const supervisorLabel = row.showSupervisorName && hasName ? name : "Supervisor";
  const email = [row.supervisor_route === "gateway" ? "Home gateway" : undefined, row.account_email?.trim()].filter(Boolean).join(" · ");
  const account = email ? `<span class="conversation-account" data-testid="conversation-account" title="${escapeHtml(email)}">(${escapeHtml(email)})</span>` : "";
  const crown = row.crownHeld ? crownMarkup() : "";
  const countdown = row.crownHeld ? crownCountdownMarkup(row.crownHeld) : "";
  const codename = row.showCodename ? `${row.showSupervisorName ? "" : `<span class="conversation-supervisor-name codename">${escapeHtml(name)}</span>`}${mark}` : "";
  return providerAvatarMarkup({ harness: row.harness, fallback: machineMonogram(row.host), state: row.supervisorState, className: "conversation-avatar" })
    + `<span class="conversation-who" title="${escapeHtml(loaded ? `${row.supervisor} · ${loaded}` : row.supervisor)}"><span class="conversation-role" data-testid="conversation-role">${escapeHtml(supervisorLabel)}</span>${crown}${countdown}${codename}${word}</span>`
    + time
    + account
    + marks
    + (note ? `<span data-testid="conversation-preview" class="conversation-preview${row.unreachable ? " unreachable" : row.interrupted ? " interrupted" : draft ? " draft" : ""}">${emojiMarkup(note)}</span>` : "")
    + spoken;
}

function revealWhole(control: HTMLElement): void {
  const parent = control.parentElement;
  const list = control.closest<HTMLElement>("nav, #conversation-list")
    ?? (parent?.classList.contains("conversation-group") ? parent.parentElement : parent);
  if (!list) return;
  const edge = list.getBoundingClientRect().bottom;
  const lowest = Math.max(...[...control.querySelectorAll("button")].map((button) => button.getBoundingClientRect().bottom));
  if (Number.isFinite(lowest) && lowest > edge) list.scrollTop += Math.ceil(lowest - edge) + 1;
}

const FINISH_ICON = html`<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M4 17V3h12l-3 4 3 4H4"/></svg>`;
const END_ICON = html`<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true" focusable="false"><path d="M10 3v6"/><path d="M6.2 5.6a6 6 0 1 0 7.6 0"/></svg>`;

export const ENDED_NOTICE_MS = 8_000;

const CROWN_ARRIVAL_MS = 400;

export const ROW_TAP_SLOP_PX = 10;
export const ROW_TAP_CLICK_WAIT_MS = { mouse: 0, touch: 300, absorb: 600 } as const;

export class ConversationList {
  private nodes = new Map<string, HTMLButtonElement>();
  private extras = new Map<string, HTMLElement>();
  private ending = new Map<string, "confirm" | "ending" | { error: string; announce: boolean }>();
  private readonly reloadConfirming = new Set<string>();
  private latest?: { container: HTMLElement; rows: readonly ConversationRow[]; open: (row: ConversationRow, event?: MouseEvent) => void; end?: (row: ConversationRow) => Promise<void>; reload?: (row: ConversationRow) => void; resume?: (row: ConversationRow) => void; bestow?: (row: ConversationRow) => Promise<void> };
  private bestowing = new Map<string, "confirm" | "passing" | { error: string; announce: boolean }>();
  private crowned?: string;
  private crownAnnouncer?: HTMLParagraphElement;
  private ended?: { text: string; after?: string; before?: string; group?: string; timer: ReturnType<typeof setTimeout> };
  private endedNode?: HTMLParagraphElement;
  private announcer?: HTMLParagraphElement;
  private press?: { pointerId: number; pointerType: string; key: string; x: number; y: number; released: boolean; opened?: boolean; timer?: ReturnType<typeof setTimeout> };
  private watched?: Document;
  render(container: HTMLElement, rows: readonly ConversationRow[], open: (row: ConversationRow, event?: MouseEvent) => void, end?: (row: ConversationRow) => Promise<void>, reload?: (row: ConversationRow) => void, resume?: (row: ConversationRow) => void, bestow?: (row: ConversationRow) => Promise<void>): void {
    this.latest = { container, rows, open, end, reload, resume, bestow };
    const document = container.ownerDocument;
    this.watch(document);
    const ordered: HTMLElement[] = [];
    const current = new Set(rows.map((row) => row.key));
    for (const [key, node] of this.nodes) {
      if (!current.has(key) || !container.contains(node)) { node.remove(); this.nodes.delete(key); }
    }
    for (const key of this.ending.keys()) if (!current.has(key)) this.ending.delete(key);
    for (const [key, state] of this.bestowing) if (!current.has(key) || (state !== "passing" && !rows.find((row) => row.key === key)?.canBestow)) this.bestowing.delete(key);
    const holder = rows.find((row) => row.crownHeld)?.key;
    const crownMoved = holder !== undefined && this.crowned !== undefined && holder !== this.crowned;
    if (holder !== undefined) this.crowned = holder;
    const extrasKept = new Set<string>();
    const groups = new Map<HTMLElement, HTMLElement>();
    const extra = (key: string, make: () => HTMLElement): HTMLElement => {
      let node = this.extras.get(key);
      if (!node) { node = make(); this.extras.set(key, node); }
      extrasKept.add(key);
      return node;
    };
    for (const row of rows) {
      if (row.lead) ordered.push(row.lead);
      if (row.group?.first) {
        const head = extra(`group:${row.group.key}`, () => { const node = document.createElement("p"); node.className = "conversation-group-head"; node.dataset.testid = "conversation-group-head"; return node; });
        if (head.textContent !== row.group.label) head.textContent = row.group.label;
        const group = extra(`container:${row.group.key}`, () => {
          const node = document.createElement("div");
          node.className = "conversation-group";
          node.setAttribute("role", "group");
          return node;
        });
        group.setAttribute("aria-label", row.group.label);
        groups.set(head, group);
        ordered.push(head);
      }
      let node = this.nodes.get(row.key);
      if (!node) {
        node = document.createElement("button");
        node.type = "button";
        this.nodes.set(row.key, node);
      }
      const offerBestow = Boolean(row.canBestow && bestow) || this.bestowing.get(row.key) === "passing";
      const exit = row.canEnd ? end : undefined;
      const className = `conversation-row${row.group ? " grouped" : ""}${exit ? " endable" : ""}${row.finish ? " finishable" : ""}${offerBestow ? " bestowable" : ""}${row.machineOff ? " machine-off" : ""}`;
      if (node.className !== className) node.className = className;
      node.dataset.threadKey = row.key;
      node.dataset.machineId = row.machineId;
      node.dataset.waiting = String(row.attention > 0);
      node.dataset.unread = String(row.unread ?? 0);
      if (row.group) node.dataset.mostRecent = String(row.group.active); else delete node.dataset.mostRecent;
      node.setAttribute("aria-current", String(row.selected));
      const repeatExit = (event: MouseEvent) => event.detail > 1 && this.ending.get(row.key) === "confirm";
      node.onmousedown = event => { if (repeatExit(event)) event.preventDefault(); };
      node.onclick = event => { if (!repeatExit(event)) open(row, event); };
      const markup = conversationRowMarkup(row);
      if (node.innerHTML !== markup) node.innerHTML = markup;
      const spoken = conversationRowSpokenName(row);
      if (node.getAttribute("aria-label") !== spoken) node.setAttribute("aria-label", spoken);
      if (crownMoved && row.key === holder) {
        const crowned = node;
        crowned.dataset.crownArrived = "true";
        setTimeout(() => { delete crowned.dataset.crownArrived; }, CROWN_ARRIVAL_MS);
      }
      ordered.push(node);
      if (offerBestow && bestow) {
        const control = extra(`bestow:${row.key}`, () => { const node = document.createElement("div"); node.className = "conversation-bestow"; node.dataset.testid = "conversation-bestow"; return node; });
        this.renderBestow(control, row, bestow);
        ordered.push(control);
      }
      if (exit || row.finish) {
        const control = extra(`end:${row.key}`, () => { const node = document.createElement("div"); node.className = "conversation-end"; node.dataset.testid = "conversation-end"; return node; });
        this.renderEnd(control, row, exit);
        ordered.push(control);

      }
      if (reload && !row.ended) {
        const control = extra(`reload:${row.key}`, () => {
          const node = document.createElement("div"); node.className = "conversation-reload";
          node.innerHTML = '<button type="button" tabindex="-1" data-reload-cassy="direct">Reload Cassy</button><button type="button" tabindex="-1" data-reload-cassy="confirm" class="primary" hidden>Restart and reload</button><p class="conversation-reload-receipt" role="status"></p>';
          return node;
        });
        const receipt = row.reloadReceipt;
        const pending = row.reloadPending || receipt?.phase === "queued" || receipt?.phase === "submitted";
        const command = row.reloadCommand;
        const asks = command ? confirmText(command, row.harness) : undefined;
        const unavailable = command && !command.available ? command.reason ?? "Reload Cassy is not available for this supervisor."
          : row.reloadUnavailable ?? (row.machine_online === false ? "Reconnect this machine to reload Cassy." : undefined);
        const build = row.supervisor_build?.state;
        const showReload = canShowBuild(row) && (build === "restart_needed" ||
          (build !== "current" && Boolean(row.mcp_reload_needed ?? rowVersion(row)?.update)));
        const confirming = showReload && Boolean(asks) && this.reloadConfirming.has(row.key) && !pending && !unavailable;
        if (!confirming) this.reloadConfirming.delete(row.key);
        const direct = control.querySelector<HTMLButtonElement>('[data-reload-cassy="direct"]')!;
        const confirm = control.querySelector<HTMLButtonElement>('[data-reload-cassy="confirm"]')!;
        const automatic = !pending && row.queuedReloadReason;
        const runNow = canReloadNow(receipt) || Boolean(automatic && !row.queuedReloadRequiresRestart);
        direct.hidden = !showReload && !runNow;
        confirm.hidden = !confirming;
        control.classList.toggle("confirming", confirming);
        direct.textContent = runNow ? "Reload now" : confirming ? "Cancel" : "Reload Cassy";
        direct.disabled = direct.hidden || Boolean(unavailable || ((pending || automatic) && !runNow));
        confirm.disabled = !confirming;
        direct.onclick = () => {
          if (runNow) { reload(row); return; }
          if (confirming) { this.reloadConfirming.delete(row.key); this.repaint(); return; }
          if (asks) { this.reloadConfirming.add(row.key); this.repaint(); return; }
          reload(row);
        };
        confirm.onclick = () => { this.reloadConfirming.delete(row.key); reload(row); };
        control.setAttribute("aria-label", `Cassy controls for ${row.supervisor} on ${machineName(row.host)}`);
        const status = control.querySelector<HTMLElement>(".conversation-reload-receipt")!;
        status.textContent = confirming ? asks!
          : automatic ? `Reload queued: ${automatic}.` : receipt ? `${receipt.phase === "observed" ? "" : `${receipt.phase}: `}${receipt.detail}` : row.reloadPending ? "Connecting to reload Cassy…" : !direct.hidden ? unavailable ?? "" : "";
        if (pending) status.prepend(reloadWaitNode(document));
        status.hidden = !status.textContent;
        control.hidden = direct.hidden && status.hidden;
        ordered.push(control);
      }

      if (resume && row.standby && !row.ended) {
        const control = extra(`resume:${row.key}`, () => {
          const node = document.createElement("div"); node.className = "conversation-resume";
          node.innerHTML = '<button type="button" data-resume-standby>Resume</button>';
          return node;
        });
        control.setAttribute("aria-label", `Resume ${row.supervisor} on ${machineName(row.host)} from standby`);
        const action = control.querySelector<HTMLButtonElement>("button")!;
        action.disabled = row.machine_online === false;
        action.onclick = () => resume(row);
        ordered.push(control);
      }
      if (row.finishReceipt) {
        const receipt = row.finishReceipt;
        const status = extra(`finish:${row.key}`, () => {
          const node = document.createElement("p");
          node.className = "conversation-finish-status";
          node.setAttribute("role", "status");
          return node;
        });
        const failed = ["refused", "rejected", "cancelled"].includes(receipt.phase);
        const label = failed ? "Finish failed" : receipt.phase === "observed" ? "Finish" :
          receipt.phase === "unconfirmed" ? "Finish unconfirmed" : "Finishing…";
        const text = `${label} · ${receipt.detail}`;
        if (status.textContent !== text) status.textContent = text;
        status.dataset.failed = String(failed);
        ordered.push(status);
      }
    }
    for (const [key, node] of this.extras) {
      if (!extrasKept.has(key)) { node.remove(); this.extras.delete(key); }
    }
    if (this.ended) {
      const notice = this.endedNode ??= Object.assign(document.createElement("p"), { className: "conversation-ended" });
      notice.dataset.testid = "conversation-ended";
      if (notice.textContent !== this.ended.text) notice.textContent = this.ended.text;
      ordered.splice(this.endedPlace(ordered, rows, this.ended), 0, notice);
    } else this.endedNode?.remove();
    if (end) {
      const announcer = this.announcer ??= Object.assign(document.createElement("p"), { className: "sr-only conversation-ended-status" });
      announcer.setAttribute("role", "status");
      announcer.setAttribute("aria-label", "Session ended");
      if (container.nextElementSibling !== announcer && container.parentElement) container.after(announcer);
    }
    if (bestow) {
      const announcer = this.crownAnnouncer ??= Object.assign(document.createElement("p"), { className: "sr-only conversation-crown-status" });
      announcer.setAttribute("role", "status");
      announcer.dataset.testid = "crown-status";
      const anchor = this.announcer?.parentElement === container.parentElement && this.announcer ? this.announcer : container;
      if (anchor.nextElementSibling !== announcer && anchor.parentElement) anchor.after(announcer);
    }
    const top: HTMLElement[] = [];
    const children = new Map<HTMLElement, HTMLElement[]>();
    let group: HTMLElement | undefined;
    for (const node of ordered) {
      if (groups.has(node)) {
        group = groups.get(node)!;
        top.push(group);
        children.set(group, []);
      } else if (node.classList.contains("conversation-row") && !node.classList.contains("grouped")) {
        group = undefined;
      }
      if (group) children.get(group)!.push(node);
      else top.push(node);
    }
    const place = (parent: HTMLElement, nodes: readonly HTMLElement[]) => nodes.forEach((node, index) => {
      if (parent.children[index] !== node) parent.insertBefore(node, parent.children[index] ?? null);
    });
    for (const [parent, nodes] of children) place(parent, nodes);
    place(container, top);
  }

  private neighbours(key: string): { after?: string; before?: string; group?: string } {
    const rows = this.latest?.rows ?? [];
    const index = rows.findIndex((candidate) => candidate.key === key);
    const group = rows[index]?.group?.key;
    return { after: rows[index + 1]?.key, before: index > 0 ? rows[index - 1]?.key : undefined, group: group === undefined ? undefined : `group:${group}` };
  }

  private watch(document: Document): void {
    if (this.watched === document) return;
    this.watched = document;
    const capture = { capture: true } as const;
    document.addEventListener("pointerdown", (event) => this.pressed(event), capture);
    document.addEventListener("pointermove", (event) => {
      const press = this.press;
      if (press && !press.released && event.pointerId === press.pointerId && Math.hypot(event.clientX - press.x, event.clientY - press.y) > ROW_TAP_SLOP_PX) this.forget();
    }, capture);
    document.addEventListener("pointercancel", (event) => { if (event.pointerId === this.press?.pointerId) this.forget(); }, capture);
    document.addEventListener("pointerup", (event) => this.lifted(event), capture);
    document.addEventListener("click", (event) => this.landed(event), capture);
  }

  private pressed(event: PointerEvent): void {
    this.forget();
    if (!event.isPrimary || event.button !== 0) return;
    const node = event.target instanceof Element ? event.target.closest<HTMLElement>(".conversation-row") : null;
    const key = node?.dataset.threadKey;
    if (!node || key === undefined || this.nodes.get(key) !== node) return;
    this.press = { pointerId: event.pointerId, pointerType: event.pointerType, key, x: event.clientX, y: event.clientY, released: false };
  }

  private lifted(event: PointerEvent): void {
    const press = this.press;
    if (!press || press.released || event.pointerId !== press.pointerId) return;
    if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > ROW_TAP_SLOP_PX) { this.forget(); return; }
    press.released = true;
    const touch = press.pointerType !== "mouse";
    press.timer = setTimeout(() => {
      if (this.press !== press) return;
      press.opened = true;
      const view = this.watched?.defaultView;
      const PointerClick = view?.PointerEvent ?? view?.MouseEvent;
      this.openKey(press.key, PointerClick ? new PointerClick("click", { detail: 1, pointerType: press.pointerType } as PointerEventInit) : undefined);
      if (!touch) { if (this.press === press) this.forget(); return; }
      press.timer = setTimeout(() => { if (this.press === press) this.forget(); }, ROW_TAP_CLICK_WAIT_MS.absorb);
    }, touch ? ROW_TAP_CLICK_WAIT_MS.touch : ROW_TAP_CLICK_WAIT_MS.mouse);
  }

  private landed(event: MouseEvent): void {
    const press = this.press;
    if (!press?.released || event.detail === 0) return;
    this.forget();
    if (press.opened) { event.preventDefault(); event.stopPropagation(); return; }
    const node = event.target instanceof Element ? event.target.closest<HTMLElement>(".conversation-row") : null;
    if (node && node.dataset.threadKey === press.key && this.nodes.get(press.key) === node) return;
    event.preventDefault();
    event.stopPropagation();
    this.openKey(press.key, event);
  }

  private openKey(key: string, event: MouseEvent | undefined): void {
    const row = this.latest?.rows.find((item) => item.key === key);
    if (row) this.latest!.open(row, event);
  }

  private forget(): void {
    if (this.press?.timer !== undefined) clearTimeout(this.press.timer);
    this.press = undefined;
  }

  private endedPlace(ordered: readonly HTMLElement[], rows: readonly ConversationRow[], ended: { after?: string; before?: string; group?: string }): number {
    const at = (node?: HTMLElement) => (node ? ordered.indexOf(node) : -1);
    const after = ended.after === undefined ? -1 : at(this.nodes.get(ended.after));
    if (after >= 0 && rows.find((row) => row.key === ended.after)?.group?.key === ended.group) return after;
    if (ended.before !== undefined) {
      const before = Math.max(at(this.nodes.get(ended.before)), at(this.extras.get(`end:${ended.before}`)));
      if (before >= 0) return before + 1;
    }
    return 0;
  }

  private announceEnded(row: ConversationRow, neighbours: { after?: string; before?: string }): void {
    if (this.ended) clearTimeout(this.ended.timer);
    const text = `${row.supervisor} on ${machineName(row.host)} ended.`;
    const timer = setTimeout(() => {
      if (this.ended?.timer !== timer) return;
      this.ended = undefined;
      if (this.announcer) this.announcer.textContent = "";
      this.repaint();
    }, ENDED_NOTICE_MS);
    this.ended = { text, after: neighbours.after, before: neighbours.before, group: row.group?.key, timer };
    this.repaint();
    if (this.announcer) this.announcer.textContent = text;
  }

  private repaint(): void {
    const latest = this.latest;
    if (!latest) return;
    const container = latest.container.isConnected || !latest.container.id
      ? latest.container
      : latest.container.ownerDocument.getElementById(latest.container.id) ?? latest.container;
    this.render(container, latest.rows, latest.open, latest.end, latest.reload, latest.resume, latest.bestow);
  }

  private landAfterEnd(control: HTMLElement, neighbours: { after?: string; before?: string; group?: string }): void {
    const document = control.ownerDocument;
    const active = document.activeElement;
    const lost = !active || active === document.body || !active.isConnected || control.contains(active);
    if (!lost) return;
    const row = (key?: string) => (key === undefined ? undefined : this.nodes.get(key));
    const live = (node?: HTMLElement) => (node?.isConnected ? node : undefined);
    const heading = live(neighbours.group === undefined ? undefined : this.extras.get(neighbours.group));
    const target = live(row(neighbours.after)) ?? live(row(neighbours.before)) ?? heading ?? live(this.latest?.container);
    if (!target) return;
    if (!(target instanceof HTMLButtonElement) && !target.hasAttribute("tabindex")) target.tabIndex = -1;
    target.focus({ preventScroll: false });
  }

  private renderEnd(control: HTMLElement, row: ConversationRow, end?: (row: ConversationRow) => Promise<void>): void {
    if (control.dataset.birth !== (row.birth ?? "")) {
      this.ending.delete(row.key);
      control.dataset.birth = row.birth ?? "";
    }
    const state = end ? this.ending.get(row.key) : undefined;
    const signature = JSON.stringify([row.supervisor, row.host, row.birth, !!row.finish, !!end, state]);
    if (control.dataset.signature === signature) return;
    control.dataset.signature = signature;
    control.dataset.state = state === undefined ? "idle" : typeof state === "object" ? "error" : state;
    const document = control.ownerDocument;
    const rerender = (): void => this.repaint();
    const button = (text: string, className: string, onclick: (event: MouseEvent) => void): HTMLButtonElement => {
      const node = document.createElement("button"); node.type = "button"; node.className = className; node.textContent = text; node.onclick = onclick; return node;
    };
    if (!end || state === undefined || typeof state === "object") {
      const target = `${row.supervisor} on ${machineName(row.host)}`;
      const children: Node[] = [];
      if (row.finish) {
        const finish = button("", "btn btn-quiet btn-sm btn-icon conversation-finish-ask", () => row.finish?.(row));
        setHtml(finish, FINISH_ICON);
        finish.setAttribute("aria-label", `Finish ${target}`);
        finish.title = `Finish · Wrap up ${target}`;
        children.push(finish);
      }
      if (!end) { control.replaceChildren(...children); return; }
      const ask = button("", "btn btn-quiet btn-destructive btn-sm btn-icon conversation-end-ask", () => {
        this.ending.set(row.key, "confirm");
        rerender();
        control.scrollIntoView?.({ block: "nearest" });
        revealWhole(control);
        control.querySelector<HTMLButtonElement>(".conversation-end-cancel")?.focus({ preventScroll: true });
      });
      setHtml(ask, END_ICON);
      ask.setAttribute("aria-label", `Exit ${target}`);
      ask.title = `Exit · Stop ${target} and its workers`;
      children.push(ask);
      if (typeof state === "object") {
        const error = document.createElement("span");
        error.id = `conversation-end-error:${row.key}`;
        error.className = "conversation-end-error";
        error.dataset.testid = "conversation-end-error";
        if (state.announce) error.setAttribute("role", "alert");
        error.textContent = state.error;
        ask.setAttribute("aria-describedby", error.id);
        children.push(error);
      }
      control.replaceChildren(...children);
      return;
    }
    const question = document.createElement("span"); question.className = "conversation-end-question"; question.dataset.testid = "conversation-end-question";
    question.textContent = state === "ending"
      ? `Ending ${row.supervisor}…`
      : `End ${row.supervisor} on ${machineName(row.host)}? Its supervisor and workers stop.`;
    if (state === "ending") {
      question.setAttribute("role", "status");
      question.tabIndex = -1;
      control.replaceChildren(question);
      return;
    }
    const confirm = button("Exit", "conversation-end-confirm danger", (event) => {
      if (event.detail > 1) return;
      const keyboard = control.contains(control.ownerDocument.activeElement);
      const neighbours = this.neighbours(row.key);
      this.ending.set(row.key, "ending");
      rerender();
      if (keyboard) control.querySelector<HTMLElement>(".conversation-end-question")?.focus({ preventScroll: true });
      void end(row).then(() => {
        this.ending.delete(row.key);
        this.announceEnded(row, neighbours);
        this.landAfterEnd(control, neighbours);
      }, (error) => {
        const heldFocus = control.contains(document.activeElement);
        const target = `${row.supervisor} on ${machineName(row.host)}`;
        const message = error instanceof Error && error.message === "The session is still running."
          ? `${target} is still running. Try Exit again.`
          : `Could not confirm that ${target} stopped. Check the session before trying Exit again.`;
        this.ending.set(row.key, { error: message, announce: !heldFocus });
        rerender();
        if (heldFocus) {
          control.scrollIntoView?.({ block: "nearest" });
          revealWhole(control);
          control.querySelector<HTMLButtonElement>(".conversation-end-ask")?.focus({ preventScroll: true });
        }
      });
    });
    const cancel = button("Cancel", "conversation-end-cancel", (event) => {
      if (event.detail > 1) return;
      this.ending.delete(row.key);
      rerender();
      control.querySelector<HTMLButtonElement>(".conversation-end-ask")?.focus({ preventScroll: true });
    });
    control.replaceChildren(question, cancel, confirm);
    control.onmousedown = (event) => { if (event.detail > 1) event.preventDefault(); };
  }

  private renderBestow(control: HTMLElement, row: ConversationRow, bestow: (row: ConversationRow) => Promise<void>): void {
    const state = this.bestowing.get(row.key);
    const crown = row.canBestow;
    const target = `${row.supervisor} on ${machineName(row.host)}`;
    const signature = JSON.stringify([target, crown?.holder, crown?.machine, state]);
    if (control.dataset.signature === signature) return;
    control.dataset.signature = signature;
    control.dataset.state = state === undefined ? "idle" : typeof state === "object" ? "error" : state;
    const document = control.ownerDocument;
    const button = (text: string, className: string, onclick: (event: MouseEvent) => void): HTMLButtonElement => {
      const node = document.createElement("button"); node.type = "button"; node.className = className; node.textContent = text; node.onclick = onclick; return node;
    };
    const focus = (selector: string): void => control.querySelector<HTMLElement>(selector)?.focus({ preventScroll: true });
    if (state === undefined || typeof state === "object") {
      const ask = button("Bestow", "conversation-bestow-ask", () => {
        this.bestowing.set(row.key, "confirm");
        this.repaint();
        control.scrollIntoView?.({ block: "nearest" });
        revealWhole(control);
        focus(".conversation-bestow-cancel");
      });
      ask.setAttribute("aria-label", `Bestow crown on ${target}`);
      const children: Node[] = [ask];
      if (typeof state === "object") {
        const error = document.createElement("span");
        error.id = `conversation-bestow-error:${row.key}`;
        error.className = "conversation-bestow-error";
        error.dataset.testid = "conversation-bestow-error";
        if (state.announce) error.setAttribute("role", "alert");
        error.textContent = state.error;
        ask.setAttribute("aria-describedby", error.id);
        children.push(error);
      }
      control.replaceChildren(...children);
      return;
    }
    const question = document.createElement("span"); question.className = "conversation-bestow-question"; question.dataset.testid = "conversation-bestow-question";
    if (state === "passing") {
      question.textContent = `Passing the crown to ${row.supervisor}…`;
      question.setAttribute("role", "status");
      question.tabIndex = -1;
      control.replaceChildren(question);
      return;
    }
    question.textContent = `Pass the crown from ${crown!.holder} on ${crown!.machine} to ${target}?`;
    const confirm = button("Bestow crown", "conversation-bestow-confirm", (event) => {
      if (event.detail > 1) return;
      const keyboard = control.contains(document.activeElement);
      this.bestowing.set(row.key, "passing");
      this.repaint();
      if (keyboard) focus(".conversation-bestow-question");
      void bestow(row).then(() => {
        const heldFocus = control.contains(document.activeElement) || document.activeElement === document.body;
        this.bestowing.delete(row.key);
        this.repaint();
        if (this.crownAnnouncer) this.crownAnnouncer.textContent = `${target} now holds the crown.`;
        if (heldFocus) this.nodes.get(row.key)?.focus({ preventScroll: true });
      }, (error: unknown) => {
        const heldFocus = control.contains(document.activeElement);
        const detail = error instanceof Error && "detail" in error && typeof error.detail === "string" ? ` ${error.detail}` : "";
        this.bestowing.set(row.key, { error: `Could not pass the crown to ${target}.${detail} Try Bestow again.`, announce: !heldFocus });
        this.repaint();
        if (heldFocus) {
          control.scrollIntoView?.({ block: "nearest" });
          revealWhole(control);
          focus(".conversation-bestow-ask");
        }
      });
    });
    const cancel = button("Cancel", "conversation-bestow-cancel", (event) => {
      if (event.detail > 1) return;
      this.bestowing.delete(row.key);
      this.repaint();
      focus(".conversation-bestow-ask");
    });
    control.replaceChildren(question, cancel, confirm);
    control.onmousedown = (event) => { if (event.detail > 1) event.preventDefault(); };
  }
}
