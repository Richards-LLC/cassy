import { isComposingKey } from "./form-submit";
import { menuList, watchMenu } from "./menu";
import { bindModal, closeModal, dismissModal, openModal } from "./modal";
import { HARNESS_NAME, isHarness } from "./provider-mark";
import type { CommandEntry, ModelPick } from "./supervisor-control-model";

/** Fixed semantic controls; the hub and daemon independently enforce this list. */
export type SupervisorCommand = "compact" | "clear" | "model" | "usage" | "exit" | "finish" | "standby" | "mcp" | "rewind" | "shell";
export type CommandKey = "cancel";
export interface CommandReceipt {
  client_ref: string;
  command: SupervisorCommand;
  phase: "queued" | "submitted" | "observed" | "refused" | "rejected" | "unconfirmed" | "cancelled";
  detail: string;
  output: string;
  interactive: boolean;
}
/** Commander's words for each command; which ones exist, and whether the CLI has them, is the daemon's list. */
const COMMAND_COPY: Readonly<Record<string, { effect: string; confirm?: string }>> = {
  compact: { effect: "Summarize the supervisor's context" },
  usage: { effect: "Read how much is left" },
  model: { effect: "Pick the model and its reasoning" },
  mcp: { effect: "Load the installed Cassy build and show the version it loaded" },
  clear: { effect: "Start a fresh conversation context", confirm: "Clear this supervisor's conversation context? Existing messages remain in Commander." },
  rewind: { effect: "Go back to an earlier point in the conversation", confirm: "Rewind? The harness opens its own list of earlier points; what you pick ends the conversation after it." },
  finish: { effect: "Run the supervisor's Finish skill", confirm: "Run Finish? The supervisor will wrap up its work and may end this session." },
  standby: { effect: "Finish, stop the workers and go quiet", confirm: "Go on standby? The supervisor will finish its wrap-up, stop its workers and go quiet. Resume brings them back." },
  exit: { effect: "End the supervisor's harness", confirm: "Exit this supervisor? Its harness will end. Check its handoff before leaving." },
  shell: { effect: "Type ! and a command in the message box" },
};
/** Typed names that mean the same semantic command. */
const COMMAND_ALIASES: Readonly<Record<string, string>> = { "reload-cassy": "mcp" };
function commandMatches(id: string, query: string): boolean {
  return id.startsWith(query) || Object.entries(COMMAND_ALIASES).some(([alias, target]) => target === id && query.length > 0 && alias.startsWith(query));
}

/** Codex has no MCP reconnect, so its Reload Cassy restarts the supervisor (cas-8c4f). */
export const CODEX_RELOAD_CONFIRM = "Reload Cassy? Codex reloads by restarting its supervisor on the installed build, with a fresh context. Workers keep running.";
const CODEX_CLEAR_CONFIRM = `${COMMAND_COPY.clear!.confirm} Codex also returns to its default model.`;

/** What running this entry asks the operator first, in the running harness's terms. */
export function confirmText(entry: CommandEntry, harness: string | undefined): string | undefined {
  if (!entry.destructive) return undefined;
  if (entry.confirm) return entry.confirm;
  if (harness === "codex" && entry.id === "mcp") return CODEX_RELOAD_CONFIRM;
  if (harness === "codex" && entry.id === "clear") return CODEX_CLEAR_CONFIRM;
  return COMMAND_COPY[entry.id]?.confirm ?? `Run ${entry.label}?`;
}
interface Options {
  harness(): string | undefined;
  unavailable(): string | undefined;
  label(): string;
  session: SupervisorCommandSession;
  /** Model and Usage open their own panel under the header control instead of typing a command. */
  openControl(view: "model" | "usage"): void;
}

type CommandOrigin = "composer" | "header";
interface CommandIntent {
  birth?: string;
  origin: CommandOrigin;
  command: SupervisorCommand;
  phase: "confirming" | "sending" | "failed";
  draft?: string;
  /** The text after `!`: the one line a command carries. Never stored on a receipt. */
  input?: string;
  /** The model, effort or speed a Model command asks for. */
  pick?: ModelPick;
  focus?: "cancel" | "confirm";
  message?: string;
}

/** Owns only the mounted composer's local menu, never session or lease state. */
export class SlashCommands {
  private readonly panel: HTMLElement;
  private readonly items: HTMLElement;
  private readonly navigation: ReturnType<typeof menuList>;
  private stopWatching?: () => void;
  private open = false;
  private escaped = false;
  private anchor?: HTMLElement;
  private confirmation?: { readonly dialog: HTMLDialogElement; readonly buttons: readonly HTMLButtonElement[] };
  private readonly events = new AbortController();
  constructor(private readonly input: HTMLTextAreaElement, private readonly options: Options) {
    this.panel = document.createElement("section");
    this.panel.className = "supervisor-command-palette";
    this.panel.id = "supervisor-command-palette";
    this.panel.setAttribute("aria-label", "Supervisor commands");
    this.panel.hidden = true;
    this.items = document.createElement("div");
    this.items.setAttribute("aria-label", "Supervisor commands");
    this.navigation = menuList(this.items, { entry: input, signal: this.events.signal });
    input.closest(".message")?.classList.add("has-supervisor-commands");
    input.parentElement!.insertBefore(this.panel, input);
    input.setAttribute("aria-controls", this.panel.id);
    input.setAttribute("aria-expanded", "false");
    input.addEventListener("input", () => {
      const intent = this.options.session.intent;
      if (intent && intent.phase !== "failed") return;
      this.options.session.cancel();
      this.mountAtComposer(); this.open = false; this.escaped = false; this.sync();
    }, { signal: this.events.signal });
    window.addEventListener("resize", () => this.positionDropdown(), { signal: this.events.signal });
    input.addEventListener("keydown", event => {
      if (isComposingKey(event)) return;
      if (event.key === "Enter" && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey && this.submit()) {
        event.preventDefault();
      }
    }, { capture: true, signal: this.events.signal });
    this.panel.addEventListener("keydown", event => {
      if (!this.options.session.intent) return;
      if (event.key === "Escape") { event.preventDefault(); this.dismiss(); }
    }, { signal: this.events.signal });
    this.sync();
  }
  dispose(): void { this.hide(); this.events.abort(); this.panel.remove(); this.closeConfirmation(true); }
  show(anchor?: HTMLElement, enter?: "first" | "last", forceOpen?: boolean): void {
    if (anchor && this.anchor === anchor && !this.panel.hidden) {
      if (forceOpen) this.navigation.focus(enter); else this.dismiss();
      return;
    }
    const phase = this.options.session.intent?.phase;
    if (phase === "confirming" || phase === "sending") return;
    if (phase === "failed") this.close();
    if (anchor) this.mountAtAnchor(anchor); else this.mountAtComposer();
    this.open = true; this.escaped = false; this.sync(); this.positionDropdown();
    if (enter) this.navigation.focus(enter);
  }
  close(): void {
    if (this.options.session.intent?.phase === "sending") return;
    this.hide(); this.options.session.cancel();
  }
  private hide(): void {
    this.stopWatching?.();
    this.open = false; this.escaped = true; this.panel.hidden = true;
    this.input.setAttribute("aria-expanded", "false");
    this.anchor?.setAttribute("aria-expanded", "false");
    this.visibleAnchor()?.setAttribute("aria-expanded", "false");
  }
  private dismiss(origin: CommandOrigin = this.anchor ? "header" : "composer"): void {
    this.close(); this.returnFocus(origin);
  }
  returnFocus(origin: CommandOrigin): void { this.returnTarget(origin).focus({ preventScroll: true }); }
  private returnTarget(origin: CommandOrigin): HTMLElement {
    const target = origin === "header" ? this.visibleAnchor(document.getElementById("conversation-commands") ?? undefined) : undefined;
    return target?.getClientRects().length ? target : this.input;
  }
  private mountAtAnchor(anchor: HTMLElement): void {
    this.anchor = anchor;
    this.visibleAnchor()?.after(this.panel); this.panel.classList.add("supervisor-command-dropdown");
    anchor.setAttribute("aria-controls", this.panel.id);
  }
  private mountAtComposer(): void {
    this.anchor?.setAttribute("aria-expanded", "false"); this.anchor = undefined;
    this.panel.classList.remove("supervisor-command-dropdown"); this.panel.removeAttribute("style");
    this.input.parentElement!.insertBefore(this.panel, this.input);
  }
  /** An anchor inside a closed overflow menu stands in for its visible invoker (cas-e1db). */
  private visibleAnchor(anchor = this.anchor): HTMLElement | undefined {
    if (!anchor || anchor.getClientRects().length) return anchor;
    const invoker = anchor.closest("#conversation-more-menu") ? document.getElementById("conversation-more") : null;
    return invoker?.getClientRects().length ? invoker : anchor;
  }
  private positionDropdown(): void {
    const anchor = this.visibleAnchor();
    if (!anchor || this.panel.hidden) return;
    const edge = anchor.getBoundingClientRect();
    const gap = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--space-2")) || 0;
    const width = this.panel.getBoundingClientRect().width;
    const top = edge.bottom + gap;
    this.panel.style.left = `${Math.max(gap, Math.min(edge.right - width, window.innerWidth - width - gap))}px`;
    this.panel.style.top = `${top}px`;
    this.panel.style.maxHeight = `${Math.max(0, window.innerHeight - top - gap)}px`;
  }
  /** A shell rebuild replaces the header and its Commands button; the open panel follows the new one. */
  private followAnchor(): void {
    const stale = this.anchor;
    if (!stale || stale.isConnected) return;
    const next = document.getElementById(stale.id);
    if (!next) { this.hide(); this.mountAtComposer(); return; }
    this.mountAtAnchor(next);
    if (this.panel.hidden) return;
    next.setAttribute("aria-expanded", "true");
    this.stopWatching?.(); this.watch();
  }
  reconcile(): void {
    this.followAnchor();
    const intent = this.options.session.intent;
    if (!intent) {
      this.closeConfirmation();
      if (this.panel.dataset.intentPhase) {
        delete this.panel.dataset.intentPhase;
        this.hide(); this.panel.replaceChildren(); this.mountAtComposer();
      }
      return;
    }
    const anchor = intent.origin === "header" ? document.getElementById("conversation-commands") : null;
    if (anchor && anchor !== this.anchor) this.mountAtAnchor(anchor);
    this.stopWatching?.();
    const entry = this.options.session.entries.find(item => item.id === intent.command);
    const confirm = entry && confirmText(entry, this.options.harness());
    if (entry && confirm && intent.phase !== "failed") {
      this.panel.hidden = true; this.panel.dataset.intentPhase = intent.phase;
      (this.anchor ?? this.input).setAttribute("aria-expanded", "false");
      this.visibleAnchor()?.setAttribute("aria-expanded", "false");
      this.showConfirmation(entry, confirm, intent);
      return;
    }
    this.closeConfirmation();
    this.panel.hidden = false;
    if (this.panel.dataset.intentPhase !== intent.phase) {
      this.panel.dataset.intentPhase = intent.phase;
      this.panel.replaceChildren();
      this.notice(intent.phase === "failed" ? intent.message! : "Requesting command…");
    }
    if (intent.phase !== "sending") this.watch();
    else {
      (this.anchor ?? this.input).setAttribute("aria-expanded", "true");
      this.visibleAnchor()?.setAttribute("aria-expanded", "true");
    }
    this.positionDropdown();
  }
  sync(): void {
    this.reconcile();
    if (this.options.session.intent) return;
    const query = !this.anchor && this.input.value.startsWith("/") ? this.input.value.slice(1).toLowerCase() : "";
    const suggestion = this.input.value.startsWith("/") && Object.keys(COMMAND_COPY).some(id => commandMatches(id, query));
    this.panel.hidden = this.escaped || (!this.open && !suggestion);
    this.stopWatching?.();
    if (this.panel.hidden) return;
    this.watch();
    this.panel.replaceChildren();
    const heading = document.createElement("strong"); heading.textContent = `Commands · ${this.options.label()}`; this.panel.append(heading);
    const unavailable = this.options.unavailable();
    if (unavailable) { this.notice(unavailable); return; }
    const entries = this.options.session.entries;
    const harness = this.options.harness();
    if (!entries.length) { this.notice("This supervisor did not send its command list. Restart its session on the installed build."); return; }
    if (!entries.some(entry => entry.available)) {
      this.notice(`Commander has not measured ${isHarness(harness) ? HARNESS_NAME[harness] : "this harness"}'s commands yet, so it offers none here.`);
      return;
    }
    const shown = entries.filter(entry => commandMatches(entry.id, query));
    if (!shown.length) this.notice("No supported command. Choose a listed command without arguments.");
    this.items.replaceChildren();
    if (shown.length) this.panel.append(this.items);
    for (const entry of shown) {
      const button = document.createElement("button"); button.type = "button"; button.dataset.supervisorCommand = entry.id;
      const name = document.createElement("span"); name.textContent = `/${entry.id} · ${entry.label}`;
      const effect = document.createElement("small");
      effect.textContent = entry.available ? COMMAND_COPY[entry.id]?.effect ?? "" : `Unavailable${entry.reason ? ` · ${entry.reason}` : ""}`;
      button.append(name, effect);
      if (!entry.available) button.setAttribute("aria-disabled", "true");
      button.onclick = () => { if (entry.available) this.choose(entry); };
      this.items.append(button);
    }
    this.navigation.refresh();
  }
  /** Claim only exact supported command tokens; other text uses the normal send. */
  submit(): boolean {
    if (this.input.value.startsWith("!")) return this.submitShell();
    // The normal composer trims chat text; /mcp must stay semantic even
    // when pasted with surrounding whitespace, rather than open Claude's menu.
    const trimmed = this.input.value.trim();
    const text = trimmed === "/mcp" || trimmed === "/reload-cassy" ? trimmed : this.input.value;
    const token = text.split(/\s/, 1)[0];
    const id = token.startsWith("/") ? COMMAND_ALIASES[token.slice(1)] ?? token.slice(1) : undefined;
    if (!id || !(id in COMMAND_COPY) || id === "shell") return false;
    const intent = this.options.session.intent;
    if (intent && intent.phase !== "failed") return true;
    if (intent) this.close();
    this.mountAtComposer(); this.escaped = false; this.open = true; this.sync();
    if (this.options.unavailable()) return true;
    const entry = this.options.session.entries.find(item => item.id === id);
    if (text.trimEnd() === token && entry?.available) this.choose(entry);
    return true;
  }
  /** `! <command>` runs in the harness's own shell mode, as typed at the pane (cas-4039). */
  private submitShell(): boolean {
    const intent = this.options.session.intent;
    if (intent && intent.phase !== "failed") return true;
    if (intent) this.close();
    this.mountAtComposer(); this.escaped = false; this.open = true; this.sync();
    if (this.options.unavailable()) return true;
    const line = this.input.value.slice(1).trim();
    const harness = this.options.harness();
    const refusal = !this.options.session.entries.some(entry => entry.id === "shell" && entry.available) ? `A ! command needs Claude Code's shell mode. This supervisor runs ${harness ?? "an unknown harness"}.`
      : !line ? "Type a command after the !."
      : /[\r\n]/.test(line) ? "A ! command is one line." : undefined;
    if (refusal) { this.panel.replaceChildren(); this.notice(refusal); return true; }
    this.options.session.choose("shell", false, "composer", { draft: this.input.value, input: line });
    return true;
  }
  private watch(): void {
    this.stopWatching = watchMenu(this.panel, this.anchor ?? this.input,
      (restore) => { if (restore) this.dismiss(); else this.close(); }, this.visibleAnchor());
  }
  private notice(text: string): void {
    const notice = document.createElement("p"); notice.setAttribute("role", "status"); notice.textContent = text; this.panel.append(notice);
  }
  private choose(entry: CommandEntry): void {
    const unavailable = this.options.unavailable();
    if (unavailable) { this.panel.replaceChildren(); this.notice(unavailable); return; }
    const original = this.input.value.trim();
    const typed = !this.anchor && original.startsWith("/") && commandMatches(entry.id, original.slice(1));
    const replaceDraft = (text: string) => { this.input.value = text; this.input.dispatchEvent(new Event("input", { bubbles: true })); };
    if (entry.id === "model" || entry.id === "usage") {
      this.close();
      if (typed) replaceDraft("");
      this.options.openControl(entry.id);
      return;
    }
    if (entry.id === "shell") {
      this.close();
      const kept = typed ? "" : this.input.value;
      replaceDraft(kept.startsWith("!") ? kept : `! ${kept}`); this.input.focus();
      return;
    }
    const draft = typed ? this.input.value : undefined;
    this.options.session.choose(entry.id as SupervisorCommand, !!confirmText(entry, this.options.harness()), this.anchor ? "header" : "composer", { draft });
  }
  /** Open the confirmation, or update it in place: it never closes and reopens between phases. */
  private showConfirmation(command: CommandEntry, question: string, intent: CommandIntent): void {
    const sending = intent.phase === "sending";
    if (this.confirmation) { for (const button of this.confirmation.buttons) button.disabled = sending; return; }
    const dialog = document.createElement("dialog"); dialog.className = "supervisor-command-confirmation"; dialog.setAttribute("role", "alertdialog");
    const subject = document.createElement("h2"); subject.textContent = this.options.label();
    subject.id = `${this.panel.id}-subject`; dialog.setAttribute("aria-labelledby", subject.id);
    const consequence = document.createElement("p"); consequence.textContent = question;
    consequence.id = `${this.panel.id}-consequence`; dialog.setAttribute("aria-describedby", consequence.id);
    // cas-c009: content-width actions, Cancel first and the command last.
    const actions = document.createElement("div"); actions.className = "supervisor-command-actions";
    const cancel = document.createElement("button"); cancel.type = "button"; cancel.className = "secondary"; cancel.textContent = "Cancel";
    cancel.onclick = () => { dismissModal(dialog); };
    const confirm = document.createElement("button"); confirm.type = "button"; confirm.className = "primary"; confirm.dataset.commandConfirm = command.id;
    confirm.textContent = command.label; confirm.onclick = () => this.options.session.confirm();
    cancel.disabled = confirm.disabled = sending;
    actions.append(cancel, confirm); dialog.append(subject, consequence, actions);
    // Escape and Cancel both end the intent; the dialog then closes from reconcile.
    bindModal(dialog, { beforeDismiss: () => { this.dismiss(this.options.session.intent?.origin); return false; } });
    dialog.addEventListener("focusin", event => {
      const live = this.options.session.intent;
      if (live?.phase === "confirming" && event.target instanceof HTMLButtonElement) live.focus = event.target.hasAttribute("data-command-confirm") ? "confirm" : "cancel";
    });
    document.body.append(dialog);
    this.confirmation = { dialog, buttons: [cancel, confirm] };
    openModal(dialog, { opener: this.returnTarget(intent.origin), focus: intent.focus === "confirm" ? confirm : cancel });
    dialog.addEventListener("close", () => dialog.remove());
  }
  /** `handoff`: the composer is being rebuilt, so close at once and leave focus to the rebuild. */
  private closeConfirmation(handoff = false): void {
    const open = this.confirmation;
    if (!open) return;
    this.confirmation = undefined;
    closeModal(open.dialog, handoff ? { restoreFocus: false } : {});
    if (handoff) open.dialog.remove();
  }
}

/** A timed-out Usage may still cover the native prompt. The daemon rechecks
 * the view before sending Escape; recovery never resends the command. */
/** Reload Cassy's wait (cas-8c4f): three soft dots that breathe in turn; still under reduced motion. */
export function reloadWaitNode(doc: Document): HTMLElement {
  const wait = doc.createElement("span"); wait.className = "reload-wait"; wait.setAttribute("aria-hidden", "true");
  for (let dot = 0; dot < 3; dot += 1) wait.append(doc.createElement("i"));
  return wait;
}

function canCloseUnconfirmedUsage(receipt: CommandReceipt): boolean {
  return receipt.command === "usage" && receipt.phase === "unconfirmed";
}

const PHASE_TITLE: Readonly<Record<CommandReceipt["phase"], string>> = { queued: "Queued", submitted: "Requested", observed: "Observed", refused: "Not sent", rejected: "Not changed", unconfirmed: "Unconfirmed", cancelled: "Cancelled" };

export function commandReceiptNode(receipt: CommandReceipt, step?: (key: CommandKey) => void, dismiss?: () => void): HTMLElement {
  const row = document.createElement("article"); row.className = "supervisor-command-receipt"; row.dataset.phase = receipt.phase;
  if (!receipt.interactive && !receipt.output && !canCloseUnconfirmedUsage(receipt)) row.classList.add("command-status");
  const title = document.createElement("strong"); title.textContent = `${receipt.command === "shell" ? "! command" : `/${receipt.command}`} · ${PHASE_TITLE[receipt.phase]}`;
  const detail = document.createElement("p"); detail.textContent = receipt.detail;
  row.append(title, detail);
  if (receipt.command === "mcp" && (receipt.phase === "queued" || receipt.phase === "submitted")) title.prepend(reloadWaitNode(row.ownerDocument));
  if (receipt.output) {
    const details = document.createElement("details"); const summary = document.createElement("summary"); summary.textContent = "Harness output";
    const output = document.createElement("pre"); output.textContent = receipt.output;
    details.open = receipt.command === "shell"; details.append(summary, output); row.append(details);
  }
  if ((receipt.interactive || canCloseUnconfirmedUsage(receipt)) && step) {
    const button = document.createElement("button"); button.type = "button";
    button.textContent = "Close chooser";
    button.onclick = () => step("cancel"); row.append(button);
  }
  if (dismiss) {
    const button = document.createElement("button"); button.type = "button";
    button.textContent = "×"; button.setAttribute("aria-label", "Dismiss command status"); button.title = "Dismiss command status";
    button.onclick = dismiss; row.append(button);
  }
  return row;
}

/** Reconcile by command identity so a poll cannot erase disclosure or focus. */
export function updateCommandReceipts(parent: HTMLElement, receipts: readonly CommandReceipt[], step: (ref: string, key: CommandKey) => void, dismiss?: (ref: string) => void): void {
  const kept = new Set<HTMLElement>();
  for (const receipt of receipts) {
    const existing = [...parent.children].find(child => (child as HTMLElement).dataset.commandRef === receipt.client_ref) as HTMLElement | undefined;
    const signature = JSON.stringify(receipt);
    if (existing?.dataset.signature === signature) { kept.add(existing); continue; }
    const row = commandReceiptNode(receipt, key => step(receipt.client_ref, key), dismiss ? () => dismiss(receipt.client_ref) : undefined);
    row.dataset.commandRef = receipt.client_ref; row.dataset.signature = signature;
    const focused = existing?.contains(document.activeElement);
    const label = focused ? document.activeElement?.textContent : undefined;
    const open = existing?.querySelector("details")?.open;
    if (open && row.querySelector("details")) row.querySelector("details")!.open = true;
    if (existing) existing.replaceWith(row); else parent.append(row);
    if (focused) {
      const control = [...row.querySelectorAll<HTMLElement>("button, summary")].find(node => node.textContent === label);
      row.tabIndex = -1; (control ?? row).focus();
    }
    kept.add(row);
  }
  for (const child of [...parent.children]) if (!kept.has(child as HTMLElement)) child.remove();
}

interface SessionOptions {
  unavailable(): string | undefined;
  control(): Promise<void>;
  send(message: unknown): boolean;
  changed(): void;
  birth?(): string | undefined;
  clearDraft?(original: string): void;
  completed?(origin: CommandOrigin): void;
  /** A finished command's one-line outcome, shown once as a self-clearing toast. */
  settled?(receipt: CommandReceipt): void;
  /** The hub's retained receipt for a command whose daemon is gone (cas-b521);
   * "retry" while its daemon may still run or the store is busy. */
  readRetained?(ref: string): Promise<CommandReceipt | "retry" | undefined>;
}
/** Waits before re-reading a retained receipt the hub could not answer yet. */
const RETAINED_RETRY_MS = [1_000, 2_000, 4_000];
const COMMAND_OUTCOME_WINDOW_MS = 95_000;
// Finish can outlast the short confirmation window. Keep read-only recovery
// within the daemon's ten-minute receipt retention; never resubmit the command.
const FINISH_OUTCOME_WINDOW_MS = 10 * 60_000;
/** Finish, Standby and a `!` line can outlast the short window; their daemon still observes them. */
function outlastsWindow(command: SupervisorCommand): boolean { return command === "finish" || command === "standby" || command === "shell"; }
function awaitsCommandOutcome(receipt: CommandReceipt): boolean {
  return receipt.phase === "queued" || receipt.phase === "submitted"
    || outlastsWindow(receipt.command) && receipt.phase === "unconfirmed";
}
/** The daemon's prefix on an error it answers a supervisor command with (`CommanderControl::error_prefix`). */
export const COMMAND_ERROR_PREFIX = "supervisor command failed:";
/** A finished command needs no card: its one-line outcome clears itself (cas-95ea).
 * Usage and a `!` line stay, because their card carries the output the operator asked for. */
function settlesToToast(receipt: CommandReceipt): boolean {
  return receipt.phase === "observed" && !receipt.interactive && receipt.command !== "usage" && receipt.command !== "shell";
}
/** One conversation owns its mutations and polls only for their outcomes. */
export class SupervisorCommandSession {
  private currentIntent?: CommandIntent;
  get intent(): CommandIntent | undefined {
    if (this.currentIntent && this.currentIntent.birth !== this.options.birth?.()) this.currentIntent = undefined;
    return this.currentIntent;
  }
  choose(command: SupervisorCommand, needsConfirmation: boolean, origin: CommandOrigin, extra: { draft?: string; input?: string; pick?: ModelPick } = {}): void {
    if (this.intent) return;
    const intent: CommandIntent = { birth: this.options.birth?.(), origin, command, ...extra, phase: "confirming" };
    this.currentIntent = intent;
    if (needsConfirmation) this.options.changed();
    else void this.sendIntent(intent, false);
  }
  confirm(): void {
    const intent = this.intent;
    if (intent?.phase === "confirming") void this.sendIntent(intent, true);
  }
  cancel(): void {
    if (!this.currentIntent) return;
    this.currentIntent = undefined;
    this.options.changed();
  }
  private async sendIntent(intent: CommandIntent, confirmed: boolean): Promise<void> {
    intent.phase = "sending";
    this.options.changed();
    try {
      await this.execute(intent.command, confirmed, intent);
      if (this.intent !== intent) return;
      if (intent.draft !== undefined) this.options.clearDraft?.(intent.draft);
      this.cancel();
      this.options.completed?.(intent.origin);
    } catch (error) {
      if (this.intent !== intent) return;
      intent.phase = "failed";
      intent.message = error instanceof Error ? error.message : "The command could not be sent. Try again once connected.";
      this.options.changed();
    }
  }
  readonly receipts = new Map<string, CommandReceipt>();
  private lastFinish?: { ref: string; birth?: string };
  get finishReceipt(): CommandReceipt | undefined {
    const last = this.lastFinish;
    return last && last.birth === this.options.birth?.() ? this.receipts.get(last.ref) : undefined;
  }
  private readonly dismissed = new Set<string>();
  private readonly cancelling = new Set<string>();
  get visibleReceipts(): CommandReceipt[] { return [...this.receipts.values()].filter(receipt => !this.dismissed.has(receipt.client_ref)); }
  /** Release queued work or chooser tracking only after the daemon confirms. */
  async dismiss(ref: string): Promise<void> {
    const receipt = this.receipts.get(ref);
    if (!receipt || this.cancelling.has(ref)) return;
    if (receipt.phase === "queued" || receipt.interactive) {
      this.cancelling.add(ref);
      try {
        const reason = this.options.unavailable(); if (reason) throw new Error(reason);
        await this.options.control();
        const changed = this.options.unavailable(); if (changed) throw new Error(changed);
        if (!this.options.send({ SupervisorCommandCancel: { client_ref: ref } })) throw new Error("The cancellation was not sent. Check the connection.");
        this.poll(ref);
      } catch (error) { this.cancelling.delete(ref); throw error; }
      return;
    }
    this.dismissed.add(ref); this.options.changed();
  }
  supported = false;
  /** The commands this supervisor's CLI takes, from its Welcome frame; empty before one arrives. */
  entries: readonly CommandEntry[] = [];
  private readonly polls = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly endedCommands = new Map<string, string>();
  /** A queued receipt can predate typing. Retain that uncertainty through
   * disconnect errors until a newer per-command submission/outcome arrives. */
  private readonly queuedCommands = new Set<string>();
  private readonly exitSentAt = new Map<string, number>();
  /** When the daemon last reported a long command submitted. It gives up on an unseen
   * turn itself, so its continued word means the turn is running; its silence does not. */
  private readonly runningAt = new Map<string, number>();
  /** Commands the daemon has answered with a receipt, so a later error can't mean "never ran". */
  private readonly acknowledged = new Set<string>();
  /** How many refused attempts the one visible row for each command stands for. */
  private readonly refusals = new Map<SupervisorCommand, number>();
  private requesting = false;
  constructor(private readonly options: SessionOptions) {}
  run(command: SupervisorCommand, confirmed: boolean): Promise<void> {
    return this.execute(command, confirmed);
  }
  private async execute(command: SupervisorCommand, confirmed: boolean, intent?: CommandIntent): Promise<void> {
    const reason = this.options.unavailable(); if (reason) throw new Error(reason);
    // Exit takes the place of a command the daemon still holds queued (cas-47995); one whose
    // Dismiss is in flight or failed has an unknown phase and still blocks.
    const replaceable = (receipt: CommandReceipt) => command === "exit" && receipt.phase === "queued" && !receipt.interactive
      && this.queuedCommands.has(receipt.client_ref) && !this.cancelling.has(receipt.client_ref);
    // The daemon decides whether Exit may pass a Finish or Standby turn it reports running.
    const running = (receipt: CommandReceipt) => command === "exit" && receipt.phase === "submitted" && this.runningAt.has(receipt.client_ref);
    const blocking = [...this.receipts.values()].find(receipt => (receipt.phase === "queued" || receipt.phase === "submitted" || receipt.interactive) && !replaceable(receipt) && !running(receipt));
    if (blocking) throw new Error(blocking.phase === "submitted"
      ? `/${blocking.command} has been submitted. Wait for its outcome; Dismiss cannot cancel a submitted command.`
      : `/${blocking.command} is pending. Use Dismiss command status on its card to cancel it, or Close chooser to close its native view.`);
    if (this.requesting) throw new Error("Wait for the current command request.");
    this.requesting = true;
    try { await this.request(command, confirmed, intent); } finally { this.requesting = false; }
  }
  private async request(command: SupervisorCommand, confirmed: boolean, intent?: CommandIntent): Promise<void> {
    await this.options.control();
    if (intent && this.intent !== intent) throw new Error("The supervisor selection or session changed before the command was sent.");
    const changed = this.options.unavailable(); if (changed) throw new Error(changed);
    const ref = `cmd-${crypto.randomUUID()}`;
    this.receipts.set(ref, { client_ref: ref, command, phase: "submitted", detail: "Command requested; harness execution is not confirmed yet.", output: "", interactive: false });
    if (!this.options.send({ SupervisorCommand: { client_ref: ref, command, confirmed, ...(command === "shell" ? { input: intent?.input } : {}), ...(command === "model" && intent?.pick ? { model: intent.pick } : {}) } })) {
      this.receipts.delete(ref); throw new Error("The command was not sent. Try again once connected.");
    }
    this.clearRefusals(command, false);
    for (const [other, card] of this.receipts) if (card.command === command && card.phase === "rejected") this.receipts.delete(other);
    if (command === "finish") this.lastFinish = { ref, birth: this.options.birth?.() };
    if (command === "exit") this.exitSentAt.set(ref, Date.now());
    this.options.changed(); this.poll(ref);
  }
  receive(receipt: CommandReceipt): void {
    const current = this.receipts.get(receipt.client_ref);
    if (!current || current.command !== receipt.command) return;
    if (current.phase === "cancelled") return;
    if (current.phase === "refused" && receipt.phase !== "refused") return;
    if (receipt.phase === "queued") this.queuedCommands.add(receipt.client_ref);
    else if (receipt.phase === "submitted" || receipt.phase === "observed") this.queuedCommands.delete(receipt.client_ref);
    this.receipts.set(receipt.client_ref, receipt);
    this.acknowledged.add(receipt.client_ref);
    if (receipt.phase === "submitted" && outlastsWindow(receipt.command)) this.runningAt.set(receipt.client_ref, Date.now());
    if (settlesToToast(receipt) && !this.dismissed.has(receipt.client_ref)) {
      this.dismissed.add(receipt.client_ref); this.options.settled?.(receipt);
    }
    if (this.cancelling.has(receipt.client_ref) && receipt.phase !== "queued" && receipt.phase !== "submitted" && !receipt.interactive) {
      this.cancelling.delete(receipt.client_ref); this.dismissed.add(receipt.client_ref);
    }
    if (receipt.phase !== "refused") this.clearRefusals(receipt.command);
    const ended = this.endedCommands.get(receipt.client_ref);
    if (ended !== undefined) this.settleEnded(receipt, ended);
    if (!awaitsCommandOutcome(receipt)) this.stopPoll(receipt.client_ref);
    this.options.changed();
  }
  /** Only the authenticated catalog's ended receipt may settle a vanished pane. */
  ended(reason: string): void {
    for (const receipt of this.receipts.values()) {
      if (!this.canSettleEnded(receipt)) continue;
      // A later, unrelated end is not evidence that an old Exit executed.
      if (receipt.command === "exit" && receipt.phase !== "queued") {
        const sentAt = this.exitSentAt.get(receipt.client_ref);
        if (sentAt === undefined || Date.now() - sentAt > COMMAND_OUTCOME_WINDOW_MS) continue;
      }
      this.endedCommands.set(receipt.client_ref, reason);
      this.settleEnded(receipt, reason);
      this.readRetained(receipt.client_ref);
    }
    this.options.changed();
  }
  private readonly retainedReads = new Set<string>();
  /** The daemon is gone; the receipt it left may still say how the command
   * ended. This only reads: nothing is ever resent. */
  private readRetained(ref: string, attempt = 0): void {
    const read = this.options.readRetained;
    if (!read || (attempt === 0 && this.retainedReads.has(ref))) return;
    this.retainedReads.add(ref);
    void read(ref).then(result => {
      if (result !== "retry") { if (result) this.receive(result); return; }
      const wait = RETAINED_RETRY_MS[attempt];
      if (wait !== undefined) setTimeout(() => this.readRetained(ref, attempt + 1), wait);
    }, () => undefined);
  }
  private canSettleEnded(receipt: CommandReceipt): boolean {
    return receipt.phase === "queued" || receipt.phase === "submitted" || receipt.phase === "unconfirmed" || receipt.interactive;
  }
  private settleEnded(receipt: CommandReceipt, reason: string): void {
    if (!this.canSettleEnded(receipt)) return;
    const queued = receipt.phase === "queued" || this.queuedCommands.has(receipt.client_ref);
    receipt.phase = !queued && receipt.command === "exit" ? "observed" : "unconfirmed";
    receipt.interactive = false;
    receipt.detail = queued ? `Session ended (${reason}); /${receipt.command} was last reported queued, so submission is unconfirmed.` : receipt.command === "exit"
      ? `Session ended after Exit (${reason}). See the session-ended receipt.`
      : `Session ended (${reason}); /${receipt.command} completion was not confirmed.`;
    this.stopPoll(receipt.client_ref);
  }
  reject(ref: string, detail: string, retryable = false): boolean {
    const receipt = this.receipts.get(ref); if (!receipt) return false;
    if (this.cancelling.delete(ref)) {
      // A failed Cancel does not settle the command. Keep reading its actual
      // outcome, including when it advanced before the cancellation arrived.
      this.queuedCommands.delete(ref);
      receipt.detail = detail; this.poll(ref); this.options.changed(); return true;
    }
    if (receipt.phase === "observed" || receipt.phase === "refused" || receipt.phase === "rejected" || receipt.phase === "cancelled") return true;
    // cas-6b21: a status read that met a reconnecting daemon link says nothing
    // about a command the daemon already holds (a Codex reload restarts the
    // supervisor meanwhile). Keep its own status and keep reading.
    if (retryable && this.acknowledged.has(ref) && (receipt.phase === "queued" || receipt.phase === "submitted")) return true;
    if (!this.acknowledged.has(ref) && detail.startsWith(COMMAND_ERROR_PREFIX)) {
      this.refuse(receipt, detail.slice(COMMAND_ERROR_PREFIX.length).trim());
      this.stopPoll(ref); this.options.changed(); return true;
    }
    if (receipt.phase !== "queued") receipt.phase = "unconfirmed";
    receipt.interactive = false; receipt.detail = detail;
    const ended = this.endedCommands.get(ref);
    if (ended !== undefined) this.settleEnded(receipt, ended);
    if (!awaitsCommandOutcome(receipt)) this.stopPoll(ref);
    this.options.changed(); return true;
  }
  /** The daemon wrote nothing: one row per command stands for every refused attempt. */
  private refuse(receipt: CommandReceipt, reason: string): void {
    const attempts = (this.refusals.get(receipt.command) ?? 0) + 1;
    this.clearRefusals(receipt.command);
    this.refusals.set(receipt.command, attempts);
    receipt.phase = "refused"; receipt.interactive = false;
    receipt.detail = attempts > 1 ? `${reason} Tried ${attempts} times.` : reason;
  }
  private clearRefusals(command: SupervisorCommand, resetAttempts = true): void {
    if (resetAttempts) this.refusals.delete(command);
    for (const [ref, receipt] of this.receipts) {
      if (receipt.command === command && receipt.phase === "refused") this.receipts.delete(ref);
    }
  }
  async step(ref: string, key: CommandKey): Promise<void> {
    const receipt = this.receipts.get(ref);
    if (!receipt || (!receipt.interactive && !canCloseUnconfirmedUsage(receipt))) return;
    const reason = this.options.unavailable(); if (reason) throw new Error(reason);
    await this.options.control();
    const changed = this.options.unavailable(); if (changed) throw new Error(changed);
    if (!this.options.send({ SupervisorCommandStep: { client_ref: ref, key } })) throw new Error("Closing the chooser was not sent. Check the connection.");
    receipt.phase = "submitted"; receipt.interactive = false; receipt.detail = "Closing requested; awaiting the harness's response.";
    this.options.changed(); this.poll(ref);
  }
  private stopPoll(ref: string): void { clearTimeout(this.polls.get(ref)); this.polls.delete(ref); }
  private poll(ref: string): void {
    this.stopPoll(ref);
    let started = Date.now();
    let queued = false;
    const read = () => {
      const receipt = this.receipts.get(ref);
      const cancelling = this.cancelling.has(ref);
      if (!receipt || (!cancelling && !awaitsCommandOutcome(receipt))) { this.stopPoll(ref); return; }
      if (receipt.phase === "queued" && !cancelling) queued = true;
      else if (queued) { started = Date.now(); queued = false; }
      const elapsed = Date.now() - started;
      if ((cancelling || receipt.phase !== "queued") && elapsed > COMMAND_OUTCOME_WINDOW_MS) {
        if (cancelling) { this.reject(ref, "Cancellation was not confirmed; reading the command outcome."); return; }
        const heard = this.runningAt.get(ref);
        const running = heard !== undefined && Date.now() - heard <= COMMAND_OUTCOME_WINDOW_MS && elapsed <= FINISH_OUTCOME_WINDOW_MS;
        if (receipt.phase !== "unconfirmed" && !running) this.reject(ref, "Harness execution was not observed. Check Raw output before running another command.");
        if (!outlastsWindow(receipt.command) || elapsed > FINISH_OUTCOME_WINDOW_MS) { this.stopPoll(ref); return; }
      }
      this.options.send({ SupervisorCommandStatus: { client_ref: ref } });
      this.polls.set(ref, setTimeout(read, receipt.phase === "unconfirmed" ? 5_000 : 1_000));
    };
    this.polls.set(ref, setTimeout(read, 1_000));
  }
}
