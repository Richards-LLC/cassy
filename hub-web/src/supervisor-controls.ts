import "./supervisor-controls.css";
import { accountTime } from "./accounts-model";
import { fillMeters, leastLeft, meterMarkup, namedReadings } from "./account-meters";
import { trustedHtml, setHtml } from "./html";
import { menuList, watchMenu } from "./menu";
import { HARNESS_NAME, isHarness } from "./provider-mark";
import type { SessionUsage } from "./types";
import type { ControlView, ModelOption, ModelPick, SessionModels } from "./supervisor-control-model";

function listedModels(models: SessionModels): ModelOption[] { return models.groups.flatMap(group => group.models); }

function currentOption(models: SessionModels): ModelOption | undefined {
  const model = models.current.model;
  if (!model) return undefined;
  return listedModels(models).find(option => option.id === model)
    ?? listedModels(models).find(option => model.startsWith(`${option.id}-`) && option.efforts.includes(model.slice(option.id.length + 1)));
}

function effortChoices(models: SessionModels): string[] {
  const current = currentOption(models);
  if (current) return current.efforts;
  return models.harness === "claude" ? [...new Set(listedModels(models).flatMap(option => option.efforts))] : [];
}

export function modelPick(models: SessionModels, option: ModelOption): ModelPick {
  if (models.harness === "opencode" && option.default_effort && option.efforts.includes(option.default_effort) && models.current.model !== option.id) {
    return { id: option.id, variant: option.default_effort };
  }
  if (models.harness !== "agy" || !option.efforts.length) return { id: option.id };
  const kept = models.current.effort;
  return { id: option.id, effort: kept && option.efforts.includes(kept) ? kept : option.efforts.includes("medium") ? "medium" : option.efforts[0] };
}

export function effortPick(models: SessionModels, effort: string): ModelPick {
  if (models.harness === "opencode") return { id: currentOption(models)?.id, variant: effort };
  return models.harness === "claude" ? { effort } : { id: currentOption(models)?.id, effort };
}

export function speedPick(models: SessionModels, speed: string): ModelPick {
  const current = currentOption(models);
  const effort = models.current.effort;
  return { id: current?.id, ...(effort && current?.efforts.includes(effort) ? { effort } : {}), speed };
}

export function scopeSentence(models: SessionModels): string | undefined {
  if (models.harness === "opencode") {
    const scope = "This session only. The conversation stays, and the next turn uses the model you pick.";
    return effortChoices(models).length ? `${scope} If the chat template puts the level before the messages, changing it makes the server reread the conversation. The next answer is slower once.` : scope;
  }
  const name = isHarness(models.harness) ? HARNESS_NAME[models.harness] : "this harness";
  return models.pick_scope === "session" ? `This session only. Clear returns ${name} to its default model.`
    : models.pick_scope === "default" ? `Also becomes the default for new ${name} sessions on this account.` : undefined;
}

const PILL: Record<ControlView, string[]> = { model: ["conversation-model-pill", "conversation-model-row"], usage: ["conversation-usage-pill", "conversation-usage-row"] };

export interface ControlsContext {
  harness(): string | undefined;
  models(): Promise<SessionModels>;
  usage(): SessionUsage | undefined;
  unavailable(): string | undefined;
  sheet(): boolean;
  pick(pick: ModelPick): void;
  readFromHarness(): (() => void) | undefined;
  refreshUsage(): void;
}

function node<K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text?: string): HTMLElementTagNameMap[K] {
  const made = document.createElement(tag);
  made.className = className;
  if (text !== undefined) made.textContent = text;
  return made;
}

export class ControlsPanel {
  readonly panel = node("section", "supervisor-controls-panel");
  private view?: ControlView;
  private anchor?: HTMLElement;
  private stop?: () => void;
  private navigation?: ReturnType<typeof menuList>;
  private events?: AbortController;
  private loaded?: { models?: SessionModels; error?: string };
  private requests = 0;
  constructor(private readonly context: ControlsContext) {
    this.panel.id = "supervisor-controls-panel";
    this.panel.hidden = true;
    window.addEventListener("resize", () => this.follow());
  }
  get shown(): ControlView | undefined { return this.panel.hidden ? undefined : this.view; }
  toggle(view: ControlView, enter?: "first" | "last", forceOpen?: boolean): void {
    if (this.shown === view && !forceOpen) { this.close(true); return; }
    this.show(view, enter);
  }
  show(view: ControlView, enter?: "first" | "last"): void {
    this.stop?.();
    this.view = view;
    this.loaded = undefined;
    this.anchor = this.visibleAnchor(view);
    this.panel.hidden = false;
    this.panel.dataset.view = view;
    this.panel.setAttribute("aria-label", view === "model" ? "Model" : "Usage");
    this.panel.dataset.sheet = String(this.context.sheet());
    document.body.append(this.panel);
    this.stop = watchMenu(this.panel, this.anchor, restore => this.close(restore));
    this.render();
    this.place();
    this.focusIn(enter);
    if (view === "model") void this.loadModels();
  }
  close(restore = false): void {
    this.requests += 1;
    this.stop?.();
    this.stop = undefined;
    this.events?.abort();
    this.panel.hidden = true;
    const anchor = this.anchor;
    this.anchor = undefined;
    if (restore) (anchor?.getClientRects().length || !this.view ? anchor : this.visibleAnchor(this.view))?.focus({ preventScroll: true });
  }
  dispose(): void { this.close(); this.panel.remove(); }
  reconcile(): void {
    if (!this.view || this.panel.hidden) return;
    const focused = this.panel.contains(document.activeElement);
    const reanchor = this.reanchor();
    const redraw = this.view === "usage";
    const refocus = (reanchor || redraw) && focused;
    if (reanchor) this.place();
    if (redraw) this.render();
    if (refocus) this.focusIn();
  }
  follow(): void {
    this.reanchor();
    this.place();
  }
  private reanchor(): boolean {
    if (!this.view || this.panel.hidden) return false;
    const anchor = this.visibleAnchor(this.view);
    if (anchor === this.anchor) return false;
    this.anchor = anchor;
    this.stop?.();
    this.stop = watchMenu(this.panel, anchor, restore => this.close(restore));
    return true;
  }
  private visibleAnchor(view: ControlView): HTMLElement {
    const candidates = [...PILL[view], "conversation-more", "conversation-commands"].map(id => document.getElementById(id));
    return candidates.find(item => item?.getClientRects().length) ?? candidates.find(Boolean) ?? document.body;
  }
  private place(): void {
    if (this.panel.hidden || !this.anchor) return;
    const sheet = this.context.sheet();
    this.panel.dataset.sheet = String(sheet);
    for (const side of ["left", "top", "maxHeight"] as const) this.panel.style[side] = "";
    if (sheet) return;
    const edge = this.anchor.getBoundingClientRect();
    const gap = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--space-2")) || 0;
    const width = this.panel.getBoundingClientRect().width;
    const top = edge.bottom + gap;
    this.panel.style.left = `${Math.max(gap, Math.min(edge.left, window.innerWidth - width - gap))}px`;
    this.panel.style.top = `${top}px`;
    this.panel.style.maxHeight = `${Math.max(0, window.innerHeight - top - gap)}px`;
  }
  private focusIn(enter?: "first" | "last"): void {
    const rows = [...this.panel.querySelectorAll<HTMLElement>("button:not(:disabled)")];
    const target = enter === "last" ? rows.at(-1) : this.panel.querySelector<HTMLElement>("[aria-current='true']") ?? rows[0];
    (target ?? this.panel).focus({ preventScroll: true });
  }
  private async loadModels(): Promise<void> {
    const ticket = ++this.requests;
    try {
      const models = await this.context.models();
      if (ticket !== this.requests) return;
      this.loaded = { models };
    } catch (error) {
      if (ticket !== this.requests) return;
      this.loaded = { error: error instanceof Error && error.message ? error.message : "The model list could not be read." };
    }
    const active = document.activeElement;
    const hadFocus = this.panel.contains(active) || active === document.body || active === this.anchor;
    this.render();
    this.place();
    if (hadFocus) this.focusIn();
  }
  private render(): void {
    this.events?.abort();
    this.events = new AbortController();
    this.panel.replaceChildren();
    if (this.view === "usage") this.renderUsage(); else this.renderModels();
    this.navigation = menuList(this.panel, { semantic: false, selector: "button", signal: this.events.signal });
    const current = this.panel.querySelector<HTMLElement>("[aria-current='true']");
    this.navigation.refresh(current ?? undefined);
  }
  private notice(text: string): void {
    const note = node("p", "controls-note", text);
    note.setAttribute("role", "status");
    this.panel.append(note);
  }
  private renderModels(): void {
    this.panel.append(node("strong", "controls-title", "Model"));
    const reason = this.context.unavailable();
    const loaded = this.loaded;
    if (!loaded) { this.notice("Reading the model list…"); return; }
    if (!loaded.models) { this.notice(loaded.error!); return; }
    const models = loaded.models;
    const current = currentOption(models);
    if (reason) this.notice(reason);
    const local = models.harness === "opencode";
    if (local && !current && models.current.model) this.notice(`Current model: ${models.current.model}`);
    for (const group of models.groups) {
      if (group.label) this.panel.append(node("p", "controls-heading", group.label));
      const list = node("div", "controls-list");
      list.setAttribute("role", "group");
      list.setAttribute("aria-label", group.label ?? "Models");
      for (const option of group.models) {
        const row = node("button", "controls-row");
        row.type = "button";
        row.dataset.pick = "model";
        row.dataset.value = option.id;
        row.append(node("span", "controls-name", option.label));
        if (option === current) {
          row.setAttribute("aria-current", "true");
          const mark = node("span", "controls-current", "current");
          mark.setAttribute("aria-hidden", "true");
          row.append(mark);
        }
        row.disabled = Boolean(reason);
        row.onclick = () => this.context.pick(modelPick(models, option));
        list.append(row);
      }
      this.panel.append(list);
    }
    if (!listedAny(models)) this.notice(models.reason ?? "This harness lists no models to pick from.");
    const efforts = effortChoices(models);
    const levels = efforts.map(id => ({ id, label: id === current?.default_effort ? `${id} (default)` : id }));
    if (local && levels.length && !efforts.includes("default")) {
      const configured = current?.default_effort;
      const label = configured && !efforts.includes(configured) ? `Default (${configured})` : configured ? "Model settings" : "Default";
      levels.push({ id: "default", label });
    }
    const active = models.current.effort;
    const currentLevel = local && (!active || (active === current?.default_effort && !efforts.includes(active))) ? "default" : active;
    this.segments("Reasoning", "effort", levels, currentLevel, id => effortPick(models, id), Boolean(reason));
    this.segments("Speed", "speed", current?.speeds ?? [], undefined, id => speedPick(models, id), Boolean(reason));
    const scope = scopeSentence(models);
    const read = models.read_at && models.source ? `List read ${accountTime(models.read_at)} from ${models.source}.${models.stale ? " It may be out of date." : ""}` : models.stale ? "This list may be out of date." : undefined;
    const lines = [scope, read].filter((line): line is string => Boolean(line));
    if (lines.length) this.panel.append(node("p", "controls-scope", lines.join(" ")));
    if (!local) return;
    const foot = node("div", "controls-foot");
    const refresh = node("button", "controls-action secondary", "Refresh");
    refresh.type = "button";
    // The list stays while it is read again: with no button left to hold focus, the menu would close.
    refresh.onclick = () => { refresh.textContent = "Refreshing…"; void this.loadModels(); };
    foot.append(refresh);
    this.panel.append(foot);
  }
  private segments(title: string, kind: string, choices: { id: string; label: string }[], currentId: string | undefined, pick: (id: string) => ModelPick, disabled: boolean): void {
    if (!choices.length) return;
    this.panel.append(node("p", "controls-heading", title));
    const group = node("div", "controls-segments");
    group.setAttribute("role", "group");
    group.setAttribute("aria-label", title);
    for (const choice of choices) {
      const button = node("button", "controls-segment", choice.label);
      button.type = "button";
      button.dataset.pick = kind;
      button.dataset.value = choice.id;
      if (choice.id === currentId) button.setAttribute("aria-current", "true");
      button.disabled = disabled;
      button.onclick = () => this.context.pick(pick(choice.id));
      group.append(button);
    }
    this.panel.append(group);
  }
  private renderUsage(): void {
    const harness = this.context.harness();
    const name = isHarness(harness) ? HARNESS_NAME[harness] : "this supervisor";
    this.panel.append(node("strong", "controls-title", `Usage · ${name}`));
    const usage = this.context.usage();
    const readings = namedReadings(usage?.windows ?? [], usage?.read_at);
    if (leastLeft(readings.map(item => item.reading)) === undefined) {
      this.notice(usage?.reason ?? `Cassy has no usage reading for ${isHarness(harness) ? `${name}'s` : "this supervisor's"} account.`);
    } else {
      const list = node("div", "controls-windows");
      setHtml(list, trustedHtml(readings.map(({ name: window, reading }) => meterMarkup(reading, { labelled: true, name: window })).join("")));
      fillMeters(list);
      this.panel.append(list);
    }
    const read = this.context.readFromHarness();
    if (read) this.panel.append(node("p", "controls-scope", `${name} reports plan usage only inside its own session. Reading it types /usage into this supervisor while it is idle, then closes the panel.`));
    const foot = node("div", "controls-foot");
    if (usage?.read_at) foot.append(node("span", "controls-read", `Read ${accountTime(usage.read_at)} from ${usage.source}`));
    const action = node("button", read ? "controls-action primary" : "controls-action secondary", read ? `Read from ${name}` : "Refresh");
    action.type = "button";
    action.onclick = () => { if (read) { read(); this.close(false); } else this.context.refreshUsage(); };
    foot.append(action);
    this.panel.append(foot);
  }
}

function listedAny(models: SessionModels): boolean { return models.groups.some(group => group.models.length > 0); }
