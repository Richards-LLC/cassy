/**
 * The rail's fleet controls (cas-a474, fleet-operations brief S5, 1280):
 * a ⋯ menu on each agent row, Assign… on a ready task, Ask supervisor to
 * merge on an awaiting-merge task, Add worker… and Focus epic… in the
 * section header, the inline destructive confirmation, the Undo offer and
 * one live region for every result. State lives in FleetOpsState; this only
 * draws it and reports what the operator chose.
 */

import {
  agentMenu,
  assignAction,
  awaitingMerge,
  focusEpicAction,
  gatedItems,
  idleWorkers,
  mergeRequestMessage,
  readyTask,
  requestMergeAction,
  spawnAction,
  type FleetAction,
  type FleetAgent,
  type FleetOpsState,
  type FleetTask,
  type RowNote,
  type UndoOffer,
} from "./fleet-ops";
import { epicTitle, focusEpicChoices, type ReleaseEpic } from "./progress-model";
import { field } from "./field";
import { fleetControlGate, type FleetControlGate } from "./fleet-permissions";
import { bindForm } from "./form-submit";
import { menuButton, menuList } from "./menu";
import { writeAccessPanel, type WriteAccessContext } from "./write-grant-view";
import type { Scope } from "./types";

export interface FleetOpsViewContext {
  readonly phone?: boolean;
  readonly state: FleetOpsState;
  readonly scopes: readonly Scope[];
  readonly origin: string;
  readonly now: number;
  readonly agents: readonly FleetAgent[];
  readonly tasks: readonly FleetTask[];
  readonly epics: readonly ReleaseEpic[];
  readonly supervisors: readonly string[];
  readonly currentEpic: string | null;
  /** When each awaiting-merge task was last asked about, by task id. */
  readonly asked: ReadonlyMap<string, number>;
  readonly relative: (at: number) => string;
  readonly on: FleetOpsHandlers;
  /** cas-ab04: the Write access panel's state and handlers. */
  readonly writeAccess?: WriteAccessContext;
}

type EnterMenu = "first" | "last";

export interface FleetOpsHandlers {
  toggleMenu(rowKey: string, enter?: EnterMenu, forceOpen?: boolean): void;
  choose(rowKey: string, action: FleetAction): void;
  confirm(): void;
  cancelConfirm(): void;
  openPreview(rowKey: string, task: FleetTask): void;
  sendMerge(rowKey: string, task: FleetTask): void;
  closePanels(): void;
  toggleAssign(rowKey: string, enter?: EnterMenu, forceOpen?: boolean): void;
  toggleHeader(panel: FleetHeaderPanel, enter?: EnterMenu, forceOpen?: boolean): void;
  undo(): void;
  openPairedMachines(opener: HTMLElement): void;
  dismissNotice?(): void;
}

/** The section header's small panels. */
export type FleetHeaderPanel = "add" | "focus" | "grant";

export const agentRowKey = (agent: FleetAgent): string => `agent:${agent.name}`;
export const taskRowKey = (task: FleetTask): string => `task:${task.id}`;

function button(document: Document, label: string, className: string, focusKey: string, onclick?: (event: MouseEvent) => void): HTMLButtonElement {
  const node = document.createElement("button");
  node.type = "button";
  node.className = className;
  node.textContent = label;
  node.dataset.fleetFocus = focusKey;
  if (onclick) node.onclick = onclick;
  return node;
}

/** A control the pairing cannot use: still focusable, saying why, never acting. */
function gateDisabled(node: HTMLButtonElement, gate: FleetControlGate, reasonId: string): void {
  if (gate.allowed) return;
  node.setAttribute("aria-disabled", "true");
  node.setAttribute("aria-describedby", reasonId);
  node.title = gate.reason;
  node.onclick = (event) => event.preventDefault();
}

function reasonLine(document: Document, gate: FleetControlGate, id: string, names?: string): HTMLElement | undefined {
  if (gate.allowed) return undefined;
  const line = document.createElement("small");
  line.className = "fleet-ops-reason";
  line.dataset.testid = "fleet-ops-reason";
  line.id = id;
  line.append(`${names ? `${names}: ` : ""}${gate.state}. ${gate.reason}`);
  // cas-97d58 F06: one remedy for both permissions. Paired machines shows
  // the grant (or its command, with Copy); a menu never carries a command
  // line that a 720px viewport cuts off mid-word.
  line.append(gate.grantable ? " Allow managing workers in Paired machines." : " Add it in Paired machines.");
  return line;
}

const safeId = (value: string): string => value.replace(/[^a-z0-9_-]/gi, "_");

function noteLine(document: Document, context: FleetOpsViewContext, rowKey: string): HTMLElement | undefined {
  const pending = context.state.pending.get(rowKey);
  if (pending) {
    const line = document.createElement("p");
    line.className = "fleet-ops-progress";
    line.setAttribute("role", "status");
    line.setAttribute("aria-label", "Fleet progress");
    line.tabIndex = -1;
    line.dataset.fleetFocus = `${rowKey}:progress`;
    line.textContent = pending.progress;
    return line;
  }
  const note = context.state.notes.get(rowKey);
  if (!note) return undefined;
  const line = document.createElement("p");
  line.className = `fleet-ops-note fleet-ops-note--${note.tone}`;
  line.dataset.testid = "fleet-ops-note";
  line.tabIndex = -1;
  line.dataset.fleetFocus = `${rowKey}:note`;
  appendWithSubject(document, line, note.text, rowKey.slice(rowKey.indexOf(":") + 1));
  return line;
}

/**
 * The note's text, with the row's own identifier (worker name or task id) set
 * in the row header's mono face (cas-d2df), so "Could not stop swift-lark-3: …"
 * visibly names the row it sits in. The text content is unchanged.
 */
/** Characters of mono identifier that fit the 1280 rail's ~180px note line. */
const SUBJECT_WHOLE_MAX = 24;

function appendWithSubject(document: Document, line: HTMLElement, text: string, subject: string): void {
  const at = subject ? text.indexOf(subject) : -1;
  if (at < 0) { line.textContent = text; return; }
  const name = document.createElement("span");
  // A name that fits the rail's narrowest line stays whole; a longer one
  // wraps at its hyphens like the rest of the sentence.
  name.className = subject.length <= SUBJECT_WHOLE_MAX ? "fleet-ops-note-subject fleet-ops-note-subject--whole" : "fleet-ops-note-subject";
  name.textContent = subject;
  line.append(text.slice(0, at), name, text.slice(at + subject.length));
}

/** The inline destructive confirmation (End session's pattern): the question, Cancel first, then the danger button. */
function confirmation(document: Document, context: FleetOpsViewContext, rowKey: string, action: FleetAction): HTMLElement {
  const box = document.createElement("div");
  box.className = "fleet-ops-confirm";
  box.dataset.testid = "fleet-ops-confirm";
  box.setAttribute("role", "group");
  box.setAttribute("aria-label", action.question ?? action.label);
  const question = document.createElement("p");
  question.className = "fleet-ops-question";
  question.textContent = action.question ?? action.label;
  const cancel = button(document, "Cancel", "fleet-ops-cancel btn btn-secondary btn-sm", `${rowKey}:cancel`, (event) => { if (event.detail > 1) return; context.on.cancelConfirm(); });
  // A double-click's second press lands here; only a deliberate press confirms.
  const confirm = button(document, action.label.replace(/…$/, ""), "fleet-ops-confirm-action danger btn btn-destructive btn-sm", `${rowKey}:confirm`, (event) => { if (event.detail > 1) return; context.on.confirm(); });
  const actions = document.createElement("div");
  actions.className = "fleet-ops-confirm-actions";
  actions.append(cancel, confirm);
  box.append(question, actions);
  return box;
}

function menu(document: Document, context: FleetOpsViewContext, rowKey: string, actions: readonly FleetAction[], label: string) {
  const popup = document.createElement("div");
  popup.className = "fleet-ops-menu";
  popup.setAttribute("role", "group"); popup.setAttribute("aria-label", label);
  const list = document.createElement("div");
  list.className = "fleet-ops-menu-items";
  list.setAttribute("role", "menu"); list.setAttribute("aria-label", label);
  popup.append(list);
  const items = gatedItems(actions, context.scopes, context.origin);
  // Destructive items come last, after a separator.
  let separated = false;
  // One reason per missing scope, after the items, shared by every item it disables.
  const reasons = new Map<string, { gate: FleetControlGate; names: string[]; id: string }>();
  for (const [index, { action, gate }] of items.entries()) {
    if (action.destructive && !separated && index > 0) {
      const rule = document.createElement("hr"); rule.className = "fleet-ops-separator"; list.append(rule); separated = true;
    }
    const item = button(document, action.label, `fleet-ops-item btn btn-quiet btn-row${action.destructive ? " danger btn-destructive" : ""}`, `${rowKey}:item:${action.id}`, () => context.on.choose(rowKey, action));
    if (!gate.allowed) {
      const shared = reasons.get(gate.scope) ?? { gate, names: [], id: `fleet-reason-${safeId(rowKey)}-${safeId(gate.scope)}` };
      shared.names.push(action.label.replace(/…$/, ""));
      reasons.set(gate.scope, shared);
      gateDisabled(item, gate, shared.id);
    }
    list.append(item);
  }
  for (const { gate, names, id } of reasons.values()) {
    const reason = reasonLine(document, gate, id, names.join(" and "));
    if (reason) popup.append(reason);
  }
  return { list, popup };
}

/** Form state belongs to the controller; filtering never refetches or sends an operation. */
function picker(document: Document, context: FleetOpsViewContext, rowKey: string, actions: readonly FleetAction[], label: string, subject?: string): HTMLElement {
  const { list, popup } = menu(document, context, rowKey, actions, label);
  if (!context.phone) {
    popup.dataset.fleetMenuTrigger = rowKey === "header" ? "header:focus" : `${rowKey}:assign`;
    menuList(list);
    return popup;
  }
  const panel = document.createElement("div");
  panel.className = "fleet-ops-picker";
  panel.setAttribute("role", "group"); panel.setAttribute("aria-label", label);
  const title = document.createElement("h2"); title.textContent = label;
  panel.append(title);
  if (subject) {
    const current = document.createElement("p"); current.className = "fleet-picker-context"; current.dataset.testid = "fleet-picker-context"; current.textContent = subject;
    panel.append(current);
  }
  const searchField = field(document, { kind: "search", label: "Search", name: "search", enter: "search", value: context.state.pickerQuery });
  const search = searchField.control;
  search.dataset.fleetFocus = `${rowKey}:search`;
  const empty = document.createElement("p");
  empty.className = "fleet-ops-no-match";
  empty.setAttribute("role", "status");
  list.setAttribute("role", "group");
  const navigation = menuList(list, { semantic: false, entry: search, enterAction: "focus" });
  const filter = () => {
    const query = search.value.trim().toLocaleLowerCase();
    context.state.pickerQuery = search.value;
    const entries = [...list.querySelectorAll<HTMLButtonElement>("button")];
    for (const entry of entries) entry.hidden = !entry.textContent?.toLocaleLowerCase().includes(query);
    empty.hidden = entries.some((entry) => !entry.hidden);
    empty.textContent = actions.length ? `No matches for “${search.value.trim()}”.` : "Nothing to choose yet.";
    navigation.refresh();
  };
  search.oninput = filter;
  panel.append(searchField.root, popup, empty); filter();
  return panel;
}

/** Trailing controls for one agent row. */
export function agentControls(document: Document, context: FleetOpsViewContext, agent: FleetAgent): HTMLElement {
  const rowKey = agentRowKey(agent);
  const wrap = document.createElement("div");
  wrap.className = "fleet-ops";
  const open = context.state.menuFor === rowKey;
  const trigger = button(document, "⋯", "fleet-ops-trigger btn btn-quiet btn-icon btn-lg", `${rowKey}:trigger`);
  menuButton(trigger, open, (enter, forceOpen) => context.on.toggleMenu(rowKey, enter, forceOpen), context.phone ? "dialog" : "menu");
  trigger.setAttribute("aria-label", `Actions for ${agent.name}`);
  wrap.append(trigger);
  if (open) {
    const { list, popup } = menu(document, context, rowKey, agentMenu(agent), `Actions for ${agent.name}`);
    menuList(list);
    if (!context.phone) popup.dataset.fleetMenuTrigger = `${rowKey}:trigger`;
    wrap.append(popup);
  }
  if (context.state.confirm?.rowKey === rowKey) wrap.append(confirmation(document, context, rowKey, context.state.confirm.action));
  const note = noteLine(document, context, rowKey);
  if (note) wrap.append(note);
  return wrap;
}

/** Trailing controls for one task row: Assign… on a ready task, Ask supervisor to merge on an awaiting-merge one. */
export function taskControls(document: Document, context: FleetOpsViewContext, task: FleetTask): HTMLElement | undefined {
  const rowKey = taskRowKey(task);
  const wrap = document.createElement("div");
  wrap.className = "fleet-ops";
  if (context.phone && (awaitingMerge(task) || readyTask(task))) {
    const open = context.state.menuFor === rowKey;
    const trigger = button(document, "⋯", "fleet-ops-trigger btn btn-quiet btn-icon btn-lg", `${rowKey}:trigger`);
    menuButton(trigger, open, (enter, forceOpen) => context.on.toggleMenu(rowKey, enter, forceOpen), "dialog");
    trigger.setAttribute("aria-label", `Actions for ${task.id}`);
    wrap.append(trigger);
    if (open) {
      const list = document.createElement("div"); list.className = "fleet-ops-panel fleet-ops-task-action";
      list.setAttribute("role", "group"); list.setAttribute("aria-label", `Actions for ${task.id}`);
      const parked = awaitingMerge(task);
      const item = button(document, parked ? "Ask supervisor to merge" : "Assign…", "fleet-ops-item btn btn-quiet btn-row", `${rowKey}:item:task`, () => parked ? context.on.openPreview(rowKey, task) : context.on.toggleAssign(rowKey));
      const gate = fleetControlGate(context.scopes, parked ? "ask-merge" : "assign-task", context.origin);
      const reasonId = `fleet-reason-${safeId(rowKey)}-task`;
      gateDisabled(item, gate, reasonId); list.append(item);
      const reason = reasonLine(document, gate, reasonId); if (reason) list.append(reason);
      wrap.append(list);
    }
  }
  if (awaitingMerge(task)) {
    const gate = fleetControlGate(context.scopes, "ask-merge", context.origin);
    const asked = context.asked.get(task.id);
    if (asked !== undefined && context.state.preview?.rowKey !== rowKey) {
      const line = document.createElement("p");
      line.className = "fleet-ops-asked";
      line.dataset.testid = "fleet-ops-asked";
      line.textContent = `Asked ${context.relative(asked)}`;
      wrap.append(line);
    }
    const ask = button(document, asked !== undefined ? "Ask again" : "Ask supervisor to merge", "fleet-ops-ask btn btn-secondary btn-sm", `${rowKey}:ask`, () => context.on.openPreview(rowKey, task));
    const reasonId = `fleet-reason-${safeId(rowKey)}-ask`;
    gateDisabled(ask, gate, reasonId);
    if (!context.phone) wrap.append(ask);
    const reason = reasonLine(document, gate, reasonId);
    if (reason) wrap.append(reason);
    if (context.state.preview?.rowKey === rowKey) {
      // The exact message, before it is sent.
      const preview = document.createElement("div");
      preview.className = "fleet-ops-preview";
      preview.setAttribute("role", "group");
      preview.setAttribute("aria-label", "Message to the supervisor");
      const lead = document.createElement("p"); lead.className = "fleet-ops-preview-lead"; lead.textContent = "This message goes to the supervisor:";
      const quote = document.createElement("blockquote"); quote.className = "fleet-ops-preview-text"; quote.textContent = mergeRequestMessage(task);
      const actions = document.createElement("div"); actions.className = "fleet-ops-confirm-actions";
      actions.append(
        button(document, "Cancel", "fleet-ops-cancel btn btn-secondary btn-sm", `${rowKey}:preview-cancel`, () => context.on.closePanels()),
        button(document, "Send", "fleet-ops-send primary btn btn-primary btn-sm", `${rowKey}:send`, (event) => { if (event.detail > 1) return; context.on.sendMerge(rowKey, task); }),
      );
      preview.append(lead, quote, actions);
      wrap.append(preview);
    }
  } else if (readyTask(task)) {
    const gate = fleetControlGate(context.scopes, "assign-task", context.origin);
    const open = context.state.assignFor === rowKey;
    const assign = button(document, "Assign…", "fleet-ops-assign btn btn-secondary btn-sm", `${rowKey}:assign`);
    menuButton(assign, open, (enter, forceOpen) => context.on.toggleAssign(rowKey, enter, forceOpen));
    assign.setAttribute("aria-label", `Assign ${task.id}`);
    const reasonId = `fleet-reason-${safeId(rowKey)}-assign`;
    gateDisabled(assign, gate, reasonId);
    if (!context.phone) wrap.append(assign);
    const reason = reasonLine(document, gate, reasonId);
    if (reason) wrap.append(reason);
    if (open && gate.allowed) {
      const idle = idleWorkers(context.agents);
      const actions = idle.map((agent) => assignAction(task, agent.name));
      // cas-2796a F01: the task by its title too, as Focus names the current epic.
      const choices = picker(document, context, rowKey, actions, `Assign ${task.id} to`, task.title ? `Task: ${String(task.title)}` : undefined);
      if (!actions.length && !context.phone) {
        const none = document.createElement("p"); none.className = "fleet-ops-note"; none.textContent = "No idle worker. Add worker… starts one on this task.";
        choices.append(none);
      }
      wrap.append(choices);
    }
  } else {
    return undefined;
  }
  const note = noteLine(document, context, rowKey);
  if (note) wrap.append(note);
  return wrap;
}

/** The header's reason line for a missing permission: one per scope. */
const headerReasonId = (gate: FleetControlGate): string => `fleet-reason-header-${gate.scope}`;
type MissingFleetControlGate = Extract<FleetControlGate, { readonly allowed: false }>;

function permissionName(reason: string): string {
  return reason.replace(/^Needs the /, "").replace(/ permission\.$/, "");
}

function headerInstruction(groups: readonly { gate: MissingFleetControlGate; names: string[] }[]): string {
  const actions = groups.map(({ gate }) => gate.grantable
    ? "allow managing workers"
    : `pair again to add the ${permissionName(gate.reason)} permission`);
  if (actions.length === 1 && groups[0]!.gate.grantable) return "Allow managing workers in Paired machines.";
  if (actions.length === 1) return `Pair again from Paired machines to add the ${permissionName(groups[0]!.gate.reason)} permission.`;
  return `In Paired machines, ${actions.join(", then ")}.`;
}

const permissionDisclosure = new WeakMap<FleetOpsState, boolean>();

/** The section header's Add worker… and Focus epic…, with their small panels. */
export function headerControls(document: Document, context: FleetOpsViewContext, panel: FleetHeaderPanel | undefined): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "fleet-ops-header";
  wrap.dataset.testid = "fleet-ops-header";
  const add = button(document, "Add worker…", "fleet-ops-add btn btn-secondary btn-sm", "header:add", () => context.on.toggleHeader("add"));
  add.setAttribute("aria-expanded", String(panel === "add"));
  const addGate = fleetControlGate(context.scopes, "add-workers", context.origin);
  gateDisabled(add, addGate, headerReasonId(addGate));
  const focus = button(document, "Focus epic…", "fleet-ops-focus btn btn-secondary btn-sm", "header:focus");
  menuButton(focus, panel === "focus", (enter, forceOpen) => context.on.toggleHeader("focus", enter, forceOpen), context.phone ? "dialog" : "menu");
  const focusGate = fleetControlGate(context.scopes, "focus-epic", context.origin);
  gateDisabled(focus, focusGate, headerReasonId(focusGate));
  // cas-ab04 (GH #1169): grant or revoke a task's write access outside its
  // worktree; the hub records it from this paired device.
  const grant = button(document, "Write access…", "fleet-ops-grant btn btn-secondary btn-sm", "header:grant", () => context.on.toggleHeader("grant"));
  grant.setAttribute("aria-expanded", String(panel === "grant"));
  const grantGate = fleetControlGate(context.scopes, "write-access", context.origin);
  gateDisabled(grant, grantGate, headerReasonId(grantGate));
  if (addGate.allowed) wrap.append(add);
  if (focusGate.allowed) wrap.append(focus);
  if (context.writeAccess && grantGate.allowed) wrap.append(grant);
  const gated: [FleetControlGate, string][] = [[addGate, "Add worker"], [focusGate, "Focus epic"]];
  if (context.writeAccess) gated.push([grantGate, "Write access"]);
  const byScope = new Map<string, { gate: MissingFleetControlGate; names: string[] }>();
  for (const [gate, name] of gated) {
    if (gate.allowed) continue;
    const group = byScope.get(gate.scope) ?? { gate, names: [] };
    group.names.push(name); byScope.set(gate.scope, group);
  }
  const groups = [...byScope.values()];
  if (groups.length) {
    const disclosure = document.createElement("details"); disclosure.className = "fleet-permissions"; disclosure.dataset.testid = "fleet-permissions";
    disclosure.open = permissionDisclosure.get(context.state) ?? false;
    disclosure.ontoggle = () => permissionDisclosure.set(context.state, disclosure.open);
    const summary = document.createElement("summary"); summary.dataset.testid = "fleet-permissions-summary";
    summary.textContent = !addGate.allowed && !focusGate.allowed && (!context.writeAccess || !grantGate.allowed) ? "View only · Permissions" : "Limited access · Permissions";
    const explanation = document.createElement("p");
    explanation.textContent = headerInstruction(groups);
    const link = document.createElement("a"); link.id = "fleet-paired-machines"; link.href = "#paired-machines"; link.textContent = "Open Paired machines";
    link.onclick = event => { event.preventDefault(); context.on.openPairedMachines(link); };
    disclosure.append(summary, explanation, link); wrap.append(disclosure);
  }
  if (panel === "add" && addGate.allowed) {
    // cas-5d53: titled and labelled like Write access; the heading names the group and its phone sheet.
    const form = document.createElement("form");
    form.className = "fleet-ops-panel fleet-ops-add-panel";
    form.setAttribute("aria-labelledby", "fleet-ops-add-title");
    form.dataset.closeLabel = "Close add workers";
    const title = document.createElement("h3"); title.id = "fleet-ops-add-title"; title.className = "write-grant-title"; title.textContent = "Add workers";
    const count = field(document, { kind: "radios", label: "How many", name: "count", value: "1", options: ["1", "2", "3", "4"].map(n => [n, n] as const) });
    const start = field(document, {
      kind: "select", label: "Start on", name: "start",
      options: [["", "No task yet"], ...context.tasks.filter(readyTask).map(task => [task.id, `${task.id}${task.title ? ` · ${task.title}` : ""}`] as const)],
    });
    const go = button(document, "Add", "fleet-ops-add-go primary btn btn-primary btn-sm", "header:add-go");
    go.type = "submit";
    bindForm(form, () => context.on.choose("header", spawnAction(Number(new FormData(form).get("count")), start.control.value || undefined)));
    const actions = document.createElement("div"); actions.className = "write-grant-actions"; actions.append(go);
    form.append(title, count.root, start.root, actions);
    wrap.append(form);
  }
  if (panel === "focus" && focusGate.allowed) {
    const current = context.currentEpic ? context.epics.find(epic => epic.id === context.currentEpic) ?? { id: context.currentEpic } : null;
    const actions = focusEpicChoices(context.epics, context.supervisors, context.currentEpic).map(epic => focusEpicAction(epic, current));
    const choices = picker(document, context, "header", actions, "Focus epic", current ? `Current focus: ${epicTitle(current) || "Not reported"}` : "No epic focused.");
    choices.classList.add("fleet-ops-epics");
    if (!actions.length && !context.phone) {
      const empty = document.createElement("p"); empty.setAttribute("role", "status"); empty.textContent = "No other live epics to focus."; choices.append(empty);
    }
    wrap.append(choices);
  }
  if (panel === "grant" && grantGate.allowed && context.writeAccess) wrap.append(writeAccessPanel(document, context.writeAccess));
  const note = noteLine(document, context, "header");
  if (note) wrap.append(note);
  return wrap;
}

/** The Undo offer for the last reversible action, while it lasts. */
export function undoBar(document: Document, context: FleetOpsViewContext): HTMLElement | undefined {
  const offer = context.state.currentUndo(context.now);
  if (!offer || (context.phone && context.state.phoneNoticeDismissed(offer))) return undefined;
  const bar = document.createElement("div");
  bar.className = "fleet-ops-undo";
  bar.dataset.testid = "fleet-ops-undo";
  const text = document.createElement("span"); text.textContent = offer.label;
  const undo = button(document, "Undo", "fleet-ops-undo-action btn btn-secondary btn-sm", "undo", () => context.on.undo());
  // Shell focus restoration uses the control's id after replacing its nodes.
  undo.id = "fleet-undo-action";
  bar.append(text, undo);
  // cas-2796a F03: dismissing the floating offer no longer forfeits Undo in
  // silence: Undo stays in Tasks & progress for the rest of its window, and
  // the × says so.
  if (context.phone) appendNoticeDismiss(document, context, bar, offer, "Dismiss; Undo stays in Tasks & progress");
  return bar;
}

/**
 * cas-97d58 F12: a destructive action's result, where the Undo would be. It
 * takes focus (so it scrolls into view at 1280×720) and needs no Undo.
 */
export function resultBar(document: Document, context: FleetOpsViewContext): HTMLElement | undefined {
  const result = context.state.currentResult(context.now);
  if (!result) return undefined;
  const bar = document.createElement("div");
  bar.className = "fleet-ops-result";
  bar.dataset.testid = "fleet-ops-result";
  bar.tabIndex = -1;
  bar.dataset.fleetFocus = "result";
  const text = document.createElement("span"); text.textContent = result.label;
  bar.append(text);
  return bar;
}

function appendNoticeDismiss(document: Document, context: FleetOpsViewContext, bar: HTMLElement, notice: FleetAction | RowNote | UndoOffer, label = "Dismiss fleet notice"): void {
  const close = button(document, "×", "fleet-notice-dismiss btn btn-quiet btn-icon btn-sm", "phone-notice-dismiss", () => {
    context.state.dismissPhoneNotice(notice);
    context.on.dismissNotice?.();
  });
  close.setAttribute("aria-label", label);
  if (label !== "Dismiss fleet notice") close.title = label;
  close.id = "fleet-phone-notice-dismiss";
  bar.append(close);
}

/** Undo's in-flight or refused result remains visible even after the progress sheet closes. */
export function phoneFleetNotice(document: Document, context: FleetOpsViewContext): HTMLElement | undefined {
  const pending = [...context.state.pending].at(-1);
  const refused = [...context.state.notes].at(-1);
  if (!pending && !refused) return undefined;
  const [row, value] = pending ?? refused!;
  if (context.state.phoneNoticeDismissed(value)) return undefined;
  const bar = document.createElement("div");
  bar.className = "fleet-ops-undo";
  bar.tabIndex = -1;
  bar.dataset.fleetFocus = `${row}:${pending ? "progress" : "note"}`;
  const text = document.createElement("span"); text.textContent = "progress" in value ? value.progress : value.text;
  bar.append(text);
  appendNoticeDismiss(document, context, bar, value);
  return bar;
}
