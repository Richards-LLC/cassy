import { escapeHtml, projectTitle } from "./cloud-brand";
import type { HubRestartState } from "./machine-version";
import { buildWord, fleetUpdate, installedVersion, laneMarkup, machineLane, machineUpdate, markLane, type Lane, type LaneMachine } from "./project-lanes";
import { splitBar } from "./progress-view";
import { plainTextMarkdown } from "./markdown-renderer";
import { ConversationList, machineName, mostRecentConversation, rowProjectName, type ConversationRow } from "./conversation-list";
import { crownCountdownMarkup, crownMarkup, holdsCrown, projectCrown } from "./project-crown";

export type NavigationMachine = LaneMachine;
type Filter = "all" | "needs-you" | `machine:${string}`;
type Open = (row: ConversationRow, event?: MouseEvent) => void;
type End = (row: ConversationRow) => Promise<void>;
interface Options { machines?: readonly NavigationMachine[]; searchActive?: boolean; reload?: (row: ConversationRow) => void; resume?: (row: ConversationRow) => void; bestow?: (row: ConversationRow) => Promise<void>; canBestow?: (row: ConversationRow) => boolean;
  /** Restart a machine's lagging hub on its installed binary (cas-b01a). */
  restartHub?: (machineId: string) => Promise<void>;
  /** Why this pairing may not restart that machine's hub; nothing when it may. */
  hubRestartDenied?: (machineId: string) => string | undefined;
  /** The clock an update's settling window is read against; the wall clock by default. */
  now?: number }
interface Card { node: HTMLElement; heading: HTMLElement; toggle: HTMLButtonElement; chips: HTMLElement; head: { markup?: string }; lanes: Map<string, { node: HTMLElement; markup?: string }>; summary: HTMLElement; summaryKey?: string; crown: HTMLElement; body: HTMLElement; rows: ConversationList }
const COLLAPSED_KEY = "commander.collapsed-projects";
const needsYou = (row: ConversationRow) => row.attention > 0 || row.needsYou === true;
const projectName = (row: ConversationRow) => rowProjectName(row) || row.supervisor;
/** The project a conversation belongs to, as the register groups it. Live
 * epics use the same key, so they never show another project's work. */
export const sessionProjectKey = (row: Pick<ConversationRow, "project" | "projectDir" | "key">): string => row.project?.trim() || projectTitle(row.projectDir) || row.key;
const projectKey = sessionProjectKey;

/**
 * cas-ade2: the register's order is alphabetical and never follows activity,
 * so a live update cannot move a card or a row. Cards sort by project name
 * (case-insensitive, then canonical id); rows by supervisor name, then
 * machine, then session. cas-b01a: a card on several machines keeps each
 * machine's rows together under its line, machines in name order.
 */
const collator = new Intl.Collator("en", { sensitivity: "base", numeric: true });
const byText = (a: string, b: string) => collator.compare(a, b) || (a < b ? -1 : a > b ? 1 : 0);
export function compareProjectCards(a: readonly ConversationRow[], b: readonly ConversationRow[]): number {
  return byText(projectName(a[0]!), projectName(b[0]!)) || byText(projectKey(a[0]!), projectKey(b[0]!));
}
export function compareSupervisorRows(a: ConversationRow, b: ConversationRow): number {
  return byText(a.supervisor, b.supervisor) || byText(machineName(a.host), machineName(b.host))
    || byText(a.machineId, b.machineId) || byText(a.session, b.session);
}

/** The project register composes the existing keyed row renderer, so pointer
 * intent, confirmation and focus behavior have one implementation. */
export class ProjectNavigation {
  // Row renderers own page-lifetime gesture listeners. Reuse each project's
  // renderer when a filter detaches and later restores its card.
  private cards = new Map<string, Card>();
  private shortcuts = new Map<string, HTMLButtonElement>();
  private pinned?: HTMLElement;
  private empty?: HTMLElement;
  private fleet?: HTMLElement;
  /** A pressed Restart hub, until that machine's hub no longer lags. */
  private restarts = new Map<string, Exclude<HubRestartState, "idle">>();
  private filter: Filter = "all";
  private collapsed = new Set<string>();
  private latest?: { container: HTMLElement; rows: readonly ConversationRow[]; open: Open; end?: End; options: Options };

  constructor() {
    try {
      const values: unknown = JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? "[]");
      if (Array.isArray(values)) this.collapsed = new Set(values.filter((value): value is string => typeof value === "string"));
    } catch { /* Storage may be unavailable; this device still works in memory. */ }

  }

  private save(): void {
    try { localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...this.collapsed])); } catch { /* No storage requirement for navigation. */ }
  }

  setFilter(filter: Filter): void {
    this.filter = filter;
    this.repaint();
  }

  /** A waiting conversation's Needs you shortcut, when it is on the page. A machine filter that hides it gives way. */
  waitingShortcut(key: string): HTMLButtonElement | undefined {
    const shown = (): HTMLButtonElement | undefined => { const shortcut = this.shortcuts.get(key); return shortcut?.isConnected ? shortcut : undefined; };
    if (!shown() && this.filter.startsWith("machine:") && this.latest?.rows.some(row => row.key === key && needsYou(row) && !row.ended)) this.setFilter("all");
    return shown();
  }

  private repaint(): void {
    const latest = this.latest;
    if (latest) this.render(latest.container, latest.rows, latest.open, latest.end, latest.options);
  }

  /** Draw one machine line into its element and wire its two controls. */
  private paintLane(node: HTMLElement, kept: { markup?: string }, lane: Lane, options: Options): void {
    if (!lane.hubLag) this.restarts.delete(lane.machineId);
    const denied = options.restartHub ? options.hubRestartDenied?.(lane.machineId) : "";
    const markup = laneMarkup(lane, denied === undefined ? { state: this.restarts.get(lane.machineId) ?? "idle" } : { denied });
    // Compare the generated input so an unchanged catalog tick keeps the focused control.
    if (kept.markup !== markup) { node.innerHTML = markup; kept.markup = markup; }
    markLane(node, lane);
    const chip = node.querySelector<HTMLButtonElement>("[data-project-machine]");
    if (chip) chip.onclick = () => this.setFilter(`machine:${lane.machineId}`);
    const restart = node.querySelector<HTMLButtonElement>("[data-hub-restart]");
    if (restart) restart.onclick = () => {
      this.restarts.set(lane.machineId, "restarting");
      this.repaint();
      void options.restartHub!(lane.machineId).catch(() => { this.restarts.set(lane.machineId, "failed"); this.repaint(); });
    };
  }

  /** The footer's existing machine chooser uses the same filter state. */
  renderMachineFilters(container: HTMLElement, machines: readonly NavigationMachine[], chosen: () => void): void {
    container.hidden = machines.length === 0;
    this.filters(container, machines, chosen);
  }

  private filters(container: HTMLElement, machines: readonly NavigationMachine[], chosen?: () => void): void {
    container.setAttribute("role", "group");
    container.setAttribute("aria-label", "Filter conversations");
    const choices: [Filter, string][] = [["all", "All"], ...machines.map((machine): [Filter, string] => [`machine:${machine.id}`, machineName(machine.label)])];
    const kept = new Set<HTMLElement>();
    choices.forEach(([value, label], index) => {
      let button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.dataset.navFilter === value);
      if (!button) { button = container.ownerDocument.createElement("button"); button.type = "button"; button.dataset.navFilter = value; }
      button.className = "conversation-filter";
      if (button.textContent !== label) button.textContent = label;
      button.setAttribute("aria-pressed", String(this.filter === value));
      button.onclick = () => { this.setFilter(value); chosen?.(); };
      kept.add(button);
      if (container.children[index] !== button) container.insertBefore(button, container.children[index] ?? null);
    });
    for (const child of [...container.children]) if (!kept.has(child as HTMLElement)) child.remove();
  }

  /**
   * cas-da546: beside search, one Needs you toggle with its count, and the
   * machine a card's dot chose with a way back to every machine. The footer's
   * machine chooser keeps the full list.
   */
  private quickFilters(container: HTMLElement, machines: readonly NavigationMachine[], waiting: number): void {
    container.setAttribute("role", "group");
    container.setAttribute("aria-label", "Filter conversations");
    // A chosen machine that has left the catalog is still named, so the way back stays.
    const machine = this.filter.startsWith("machine:") ? machines.find(item => `machine:${item.id}` === this.filter) ?? { id: this.filter.slice(8), label: this.filter.slice(8) } : undefined;
    const choices: { value: Filter; label: string; markup: string; pressed: boolean; className: string }[] = [];
    if (waiting > 0 || this.filter === "needs-you") {
      const on = this.filter === "needs-you";
      choices.push({ value: on ? "all" : "needs-you", label: "Needs you", pressed: on, className: "conversation-filter needs-you-filter",
        markup: `Needs you${waiting > 0 ? ` <span class="needs-you-count">${waiting}</span>` : ""}` });
    }
    if (machine) choices.push({ value: "all", label: `Show every machine`, pressed: true, className: "conversation-filter machine-filter",
      markup: `${escapeHtml(machineName(machine.label))} <span aria-hidden="true">×</span>` });
    const kept = new Set<HTMLElement>();
    choices.forEach((choice, index) => {
      const key = choice.className.split(" ")[1]!;
      let button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.dataset.quickFilter === key);
      if (!button) { button = container.ownerDocument.createElement("button"); button.type = "button"; button.dataset.quickFilter = key; }
      button.className = choice.className;
      button.dataset.navFilter = choice.value;
      if (button.innerHTML !== choice.markup) button.innerHTML = choice.markup;
      if (key === "machine-filter") button.setAttribute("aria-label", `Showing ${machineName(machine!.label)}. ${choice.label}`); else button.removeAttribute("aria-label");
      button.setAttribute("aria-pressed", String(choice.pressed));
      button.onclick = () => this.setFilter(choice.value);
      kept.add(button);
      if (container.children[index] !== button) container.insertBefore(button, container.children[index] ?? null);
    });
    for (const child of [...container.children]) if (!kept.has(child as HTMLElement)) child.remove();
    container.hidden = choices.length === 0;
  }

  render(container: HTMLElement, rows: readonly ConversationRow[], open: Open, end?: End, options: Options = {}): void {
    this.latest = { container, rows, open, end, options };
    rows = rows.filter(row => !row.ended);
    const document = container.ownerDocument;
    const machines = options.machines ?? [...new Map(rows.map((row) => [row.machineId, { id: row.machineId, label: row.host, online: row.machine_online }])).values()];
    const filters = document.getElementById("conversation-filters");
    if (filters) this.quickFilters(filters, machines, rows.filter(needsYou).length);
    const matches = (row: ConversationRow) => this.filter === "all" || (this.filter === "needs-you" ? needsYou(row) : row.machineId === this.filter.slice(8));
    const groups = new Map<string, ConversationRow[]>();
    const machineRows = new Map<string, ConversationRow[]>();
    for (const row of rows) {
      const key = projectKey(row);
      groups.set(key, [...groups.get(key) ?? [], row]);
      machineRows.set(row.machineId, [...machineRows.get(row.machineId) ?? [], row]);
    }
    const now = options.now ?? Date.now();
    const machineOf = (id: string) => options.machines?.find(machine => machine.id === id);
    const updates = new Map([...machineRows].flatMap(([id, members]) => { const update = machineUpdate(members, now, machineOf(id)); return update ? [[id, update] as const] : []; }));
    const fleetSkew = new Set([...new Set([...machineRows.keys(), ...machines.map(machine => machine.id)])].flatMap(id => installedVersion(machineRows.get(id) ?? [], machineOf(id)) ?? [])).size > 1;
    const ordered: HTMLElement[] = [];
    const decisions = rows.filter((row) => needsYou(row) && matches(row))
      .sort((a, b) => byText(projectName(a), projectName(b)) || compareSupervisorRows(a, b));
    if (decisions.length) {
      const section = this.pinned ??= document.createElement("section");
      section.className = "needs-you-section";
      section.setAttribute("aria-label", "Needs you");
      let heading = section.querySelector("h2");
      if (!heading) { heading = document.createElement("h2"); heading.className = "project-nav-eyebrow"; heading.textContent = "Needs you"; section.append(heading); }
      const current = new Set(decisions.map((row) => row.key));
      for (const [key, node] of this.shortcuts) if (!current.has(key)) { node.remove(); this.shortcuts.delete(key); }
      decisions.forEach((row, index) => {
        let button = this.shortcuts.get(row.key);
        if (!button) { button = document.createElement("button"); button.type = "button"; button.className = "needs-you-shortcut"; this.shortcuts.set(row.key, button); }
        // cas-da546: who is asking, where, how long ago, then the question itself.
        const count = row.attention > 0 ? `<span class="needs-you-badge" aria-label="${row.attention} waiting">${row.attention}</span>` : "";
        const when = row.when ? `<span class="needs-you-when">${escapeHtml(row.when)}</span>` : "";
        const question = row.operatorQuestion ? `<q class="needs-you-question">${escapeHtml(plainTextMarkdown(row.operatorQuestion))}</q>` : `<small>${escapeHtml(row.operatorReason || "Waiting for your answer")}</small>`;
        const markup = `<span class="needs-you-line"><strong>${escapeHtml(projectName(row))}</strong><span class="needs-you-who"><span class="codename">${escapeHtml(row.supervisor)}</span> on ${escapeHtml(machineName(row.host))}</span>${when}${count}</span>${question}`;
        if (button.innerHTML !== markup) button.innerHTML = markup;
        button.onclick = (event) => { this.collapsed.delete(projectKey(row)); this.save(); open(row, event); };
        if (section.children[index + 1] !== button) section.insertBefore(button, section.children[index + 1] ?? null);
      });
      ordered.push(section);
    } else {
      this.pinned?.remove();
      for (const node of this.shortcuts.values()) node.remove();
      this.shortcuts.clear();
    }

    for (const [key, members] of [...groups].sort(([, a], [, b]) => compareProjectCards(a, b))) {
      const visible = members.filter((row) => matches(row));
      if (!visible.length) continue;
      let card = this.cards.get(key);
      if (!card) {
        const node = document.createElement("section"); node.className = "conversation-group project-card"; node.dataset.testid = "project-card"; node.setAttribute("role", "group");
        // The spoken group name and visual header share the same facts. Keep
        // the complete machine names in the spoken heading when chips wrap.
        const heading = document.createElement("p"); heading.className = "conversation-group-head sr-only"; heading.dataset.testid = "conversation-group-head"; heading.setAttribute("aria-hidden", "true");
        const toggle = document.createElement("button"); toggle.type = "button"; toggle.className = "project-card-toggle";
        const header = document.createElement("div"); header.className = "project-card-head";
        const chips = document.createElement("div"); chips.className = "project-machine-chips";
        header.append(toggle, chips);
        const summary = document.createElement("p"); summary.className = "project-card-summary";
        const crown = document.createElement("p"); crown.className = "project-card-crown"; crown.dataset.testid = "project-card-crown";
        const body = document.createElement("div"); body.className = "project-card-rows"; body.id = `project-rows-${encodeURIComponent(key)}`;
        toggle.setAttribute("aria-controls", body.id);
        node.append(heading, header, summary, crown, body);
        card = { node, heading, toggle, chips, head: {}, lanes: new Map(), summary, crown, body, rows: new ConversationList() };
        this.cards.set(key, card);
      }
      const name = projectName(members[0]!);
      const hosts = [...new Map(members.map((row) => [row.machineId, row])).values()];
      const label = `${name} · ${visible.length} ${visible.length === 1 ? "conversation" : "conversations"} on ${hosts.map((row) => machineName(row.host)).join(", ")}`;
      card.node.setAttribute("aria-label", label);
      if (card.heading.textContent !== label) card.heading.textContent = label;
      const identity = members[0]!.project?.trim();
      const markup = `<strong class="project-card-name" data-testid="project-card-name"${identity && identity !== name ? ` title="${escapeHtml(identity)}"` : ""}>${escapeHtml(name)}</strong><span class="sr-only"> ${visible.length} ${visible.length === 1 ? "conversation" : "conversations"}</span><span class="project-card-chevron" aria-hidden="true">⌄</span>`;
      if (card.toggle.innerHTML !== markup) card.toggle.innerHTML = markup;
      card.body.hidden = this.collapsed.has(key) && !options.searchActive;
      card.toggle.setAttribute("aria-expanded", String(!card.body.hidden));
      const current = card;
      card.toggle.onclick = () => {
        current.body.hidden = !current.body.hidden;
        if (current.body.hidden) this.collapsed.add(key); else this.collapsed.delete(key);
        current.toggle.setAttribute("aria-expanded", String(!current.body.hidden));
        this.save();
      };
      // cas-da546: "train 1/5 · 14 workers · 0 blocked tasks". Each fact shows only
      // when a status or the catalog reported it; a quiet project says idle.
      const live = members.filter((row) => !row.ended && row.machine_online === true && row.workerCount !== undefined);
      const workerCount = live.reduce((sum, row) => sum + row.workerCount!, 0);
      const lines = [...members].sort((a, b) => Number(b.selected) - Number(a.selected) || compareSupervisorRows(a, b)).flatMap(row => row.statusLine ? [row.statusLine] : []);
      const train = lines.find(line => line.train)?.train;
      // Supervisors report overlapping copies of one board: count each blocked task once.
      const blocked = lines.length ? new Set(lines.flatMap(line => line.blocked)).size : undefined;
      const quiet = !members.some(row => needsYou(row) || row.supervisorState === "working") && !train?.in_progress;
      const parts = [train ? `train ${train.merged}/${train.total}` : quiet ? "idle" : "",
        live.length ? workerCount ? `${workerCount} ${workerCount === 1 ? "worker" : "workers"}` : "no workers" : ""].filter(Boolean);
      const summaryKey = JSON.stringify([train, parts, blocked]);
      if (card.summaryKey !== summaryKey) {
        card.summaryKey = summaryKey;
        const text = document.createElement("span"); text.className = "project-card-status";
        text.textContent = parts.join(" · ");
        if (blocked !== undefined) {
          const count = document.createElement("span"); count.className = blocked ? "project-card-blocked" : "";
          count.textContent = `${blocked} blocked ${blocked === 1 ? "task" : "tasks"}`;
          text.append(parts.length ? " · " : "", count);
        }
        card.summary.replaceChildren(...(train ? [splitBar(document, train, `${name} train`)] : []), text);
      }
      card.summary.hidden = !card.summary.textContent && !train;
      card.node.classList.toggle("is-quiet", quiet);
      const fold = hosts.length === 1;
      const sorted = [...visible].sort((a, b) => (fold ? 0 : byText(machineName(a.host), machineName(b.host)) || byText(a.machineId, b.machineId)) || compareSupervisorRows(a, b));
      // One machine: its facts fold into the card head. Several: each gets a
      // line above its rows.
      const lanes = new Map(hosts.flatMap((host) => {
        const mine = sorted.filter(row => row.machineId === host.machineId);
        return mine.length ? [[host.machineId, machineLane(host, mine, machineRows.get(host.machineId) ?? mine, machineOf(host.machineId), updates.get(host.machineId), fleetSkew, now)] as const] : [];
      }));
      const leads = new Map<string, HTMLElement>();
      for (const [id, kept] of card.lanes) if (fold || !lanes.has(id)) { kept.node.remove(); card.lanes.delete(id); }
      if (fold) {
        this.paintLane(card.chips, card.head, lanes.get(hosts[0]!.machineId)!, options);
      } else {
        if (card.head.markup !== "") { card.chips.replaceChildren(); card.head.markup = ""; markLane(card.chips, undefined); }
        for (const [id, lane] of lanes) {
          let kept = card.lanes.get(id);
          if (!kept) {
            const node = document.createElement("div"); node.className = "project-lane"; node.dataset.testid = "project-lane";
            kept = { node }; card.lanes.set(id, kept);
          }
          this.paintLane(kept.node, kept, lane, options);
          leads.set(sorted.find(row => row.machineId === id)!.key, kept.node);
        }
      }
      card.chips.hidden = !fold;
      // The most recent session is marked where it stands; it never moves.
      const newest = mostRecentConversation(sorted);
      // The card supplies the heading; the row primitive supplies the row,
      // marks and controls. No second group wrapper is needed inside it.
      const shared = new Set(sorted.filter((row, index) => sorted.findIndex(other => other.machineId === row.machineId) !== index).map(row => row.machineId));
      // One crown per card: on the holder's row, or named here when that row is not in this list.
      const crown = projectCrown(members);
      const holder = crown ? sorted.find(row => holdsCrown(row.crown, crown)) : undefined;
      const crownMarkupNow = crown && !holder ? `${crownMarkup()}<span class="project-card-crown-name">${escapeHtml(crown.holder)}</span><span class="project-card-crown-machine">${escapeHtml(crown.machine)}</span>${crownCountdownMarkup(crown)}` : "";
      if (card.crown.innerHTML !== crownMarkupNow) card.crown.innerHTML = crownMarkupNow;
      card.crown.hidden = !crownMarkupNow;
      const offered = (row: ConversationRow) => crown && row !== holder && row.machine_online !== false && row.supervisorState !== "offline" && !row.unreachable && options.canBestow?.(row) ? crown : undefined;
      const nested = sorted.map((row) => ({ ...row, lead: leads.get(row.key), buildWord: buildWord(row, updates.get(row.machineId)), machineOff: lanes.get(row.machineId)?.state === "offline", crownHeld: row === holder ? crown : undefined, canBestow: offered(row), showCodename: shared.has(row.machineId), showSupervisorName: true, supervisorState: needsYou(row) ? "needs-you" as const : row.supervisorState ?? (row.machine_online === false ? "offline" as const : "idle" as const), group: { key, label, size: sorted.length, first: false, active: sorted.length > 1 && row === newest } }));
      card.rows.render(card.body, nested, open, end, options.reload, options.resume, options.bestow);
      ordered.push(card.node);
    }
    // One line above the cards when an update spans more than one project.
    const fleet = ordered.some(node => node !== this.pinned) ? fleetUpdate([...groups.values()], updates, machineRows, new Map(machines.map(machine => [machine.id, machineName(machine.label)]))) : undefined;
    if (fleet) {
      const line = this.fleet ??= document.createElement("p");
      line.className = "fleet-update"; line.dataset.testid = "fleet-update";
      line.dataset.updateProjects = String(fleet.projects);
      if (fleet.version) line.dataset.updateVersion = fleet.version; else delete line.dataset.updateVersion;
      if (line.textContent !== fleet.text) line.textContent = fleet.text;
      ordered.splice(ordered[0] === this.pinned ? 1 : 0, 0, line);
    }
    if (!ordered.length && rows.length) {
      const empty = this.empty ??= document.createElement("p"); empty.className = "project-nav-empty";
      empty.textContent = "No conversations match this filter. Choose All to see your projects.";
      ordered.push(empty);
    }
    const kept = new Set(ordered);
    for (const child of [...container.children]) if (!kept.has(child as HTMLElement)) child.remove();
    ordered.forEach((node, index) => { if (container.children[index] !== node) container.insertBefore(node, container.children[index] ?? null); });
  }
}
