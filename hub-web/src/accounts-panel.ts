import { AccountUsageChecks, type CheckAccountUsage } from "./account-usage-check";
import { exclusionText, fillMeters, meterMarkup, namedReadings, NOT_ON_HUB, pickReason, readAge, readings, unreachableLine, type PickReason, type WindowReading } from "./account-meters";
import "./accounts-panel.css";
import { escapeHtml } from "./cloud-brand";
import { fieldMarkup } from "./field";
import { bindForm, fieldFeedback, isComposingKey } from "./form-submit";
import { accountLoginCommand } from "./launch-session";
import { menuButton, menuButtonAttributes, menuList, watchMenu } from "./menu";
import { accountTime, type AccountChange, type AccountOperation, type AccountRow, type AccountsCatalog, type GatewayInventory, type HubAccount } from "./accounts-model";
import { html, trustedHtml, type SafeHtml } from "./html";
import { FACTORY_MANAGE_SCOPE, scopeGrantCommand } from "./pairing-scopes";
import { HARNESS_NAME, harnessOfProvider, providerAvatarMarkup } from "./provider-mark";
import { dismissModal, openModal } from "./modal";
import type { Scope } from "./types";

export interface AccountsMachine { id: string; label: string; scopes: readonly Scope[] }
export interface AccountsHost {
  machines(): AccountsMachine[];
  list(machineId: string, signal: AbortSignal): Promise<AccountsCatalog>;
  /** The machine's home gateway; a hub without the route rejects and the section stays hidden. */
  gateway(machineId: string, signal: AbortSignal): Promise<GatewayInventory>;
  checkUsage: CheckAccountUsage;
  change(machineId: string, change: AccountChange): Promise<void>;
  changed(machineId: string): void;
  copy(text: string): Promise<void>;
}
const ACTIONS: Record<AccountOperation, string> = { set_default: "Set default", rename: "Rename", disable: "Disable", enable: "Enable", remove: "Remove" };
const CLEANUP_WORD = "clean up";
/** The login the recommender would start for a provider, as New session marks it. */
function recommended(rows: readonly AccountRow[]): AccountRow | undefined {
  return rows.find(row => row.recommendation && row.login_state === "logged_in" && !row.disabled);
}
const PROVIDERS = [["claude", "Claude"], ["codex", "Codex"], ["grok", "Grok"], ["antigravity", "Antigravity"]] as const;
const PROVIDER_NAME: Record<AccountRow["provider"], string> = { claude: HARNESS_NAME.claude, codex: HARNESS_NAME.codex, grok: HARNESS_NAME.grok, antigravity: HARNESS_NAME.agy };
const oneAccount = (row: AccountRow) => row.provider === "grok" || row.provider === "antigravity";
/** Removable stale logins and duplicates sort into one cleanup group per machine; protected accounts stay in their provider group. */
const needsCleanup = (row: AccountRow) => !oneAccount(row) && row.capabilities.remove === null && (row.duplicate_of !== null || row.login_state === "stale_login");
/** The other account a duplicate copies, named for people: never its internal provider:key. */
function duplicateName(key: string, accounts: readonly AccountRow[]): string {
  const other = accounts.find(row => row.key === key);
  // The copied login's folder: its name is usually this row's own name too.
  return other?.location ? `<code title="${escapeHtml(other.location)}">${escapeHtml(other.location)}</code>` : `<strong>${escapeHtml(other?.display_name ?? key.slice(key.indexOf(":") + 1))}</strong>`;
}
/** A profile named like another harness (a Claude profile called "grok") says whose it is. */
const harnessLookalike = (row: AccountRow) => PROVIDERS.some(([id]) => id !== row.provider && id === row.display_name.trim().toLowerCase());
/** Loading keeps the ledger's shape, so rows land without reflow. */
const SKELETON = `<p role="status" class="sr-only">Loading accounts…</p><ul class="accounts-ledger accounts-skeleton" aria-hidden="true">${"<li class=\"accounts-row\"><div class=\"accounts-who\"><span class=\"skeleton-dot\"></span><span class=\"skeleton-name\"><span class=\"skeleton-line\"></span><span class=\"skeleton-line skeleton-short\"></span></span></div><div class=\"accounts-cell\"><span class=\"skeleton-line\"></span></div><div class=\"accounts-cell\"><span class=\"skeleton-line\"></span></div></li>".repeat(3)}</ul>`;
/** "7:56 AM ET" today, else "Sep 30, 7:56 AM ET". */
function readTime(instant: string, now = Date.now()): string {
  const zone = { timeZone: "America/New_York" } as const;
  const day = (at: number) => new Intl.DateTimeFormat("en-US", { ...zone, year: "numeric", month: "numeric", day: "numeric" }).format(at);
  const full = accountTime(instant);
  return day(Date.parse(instant)) === day(now) ? full.replace(/^[A-Z][a-z]{2} \d{1,2}, /, "") : full;
}
const CONFIRM_VERB: Partial<Record<AccountOperation, string>> = { remove: "remove", disable: "disable" };

const HUB_STATE: Record<string, [string, string]> = { active: ["Active", "active"], disabled: ["Disabled", "idle"], unavailable: ["Unavailable", "blocked"] };
const STANDARD_WINDOW = /week|7d|seven|^5h$|five|session/i;

function gatewayIsEnabled(gateway: GatewayInventory | undefined, catalog?: AccountsCatalog): boolean {
  if (gateway?.enabled !== undefined) return gateway.enabled;
  if (gateway && (gateway.status === "ready" || gateway.status === "unavailable")) return true;
  return Boolean(catalog?.gateway_enabled);
}

/**
 * The hub's own accounts, a sibling ledger on the same grid as the native one.
 * When gateway unified mode is enabled, these are authoritative and render first
 * with live quota meters (including fused Antigravity headroom). An older hub
 * (no route) or an unknown answer draws nothing.
 */
export function gatewaySection(machine: AccountsMachine, gateway: GatewayInventory | undefined): SafeHtml {
  if (!gateway || !["off", "ready", "unavailable"].includes(gateway.status) || !Array.isArray(gateway.accounts)) return html``;
  const name = machine.label;
  const off = gateway.status === "off";
  const authoritative = gateway.enabled ?? !off;
  if (off && gateway.inventory === "off") return html`<section class="accounts-gateway" data-testid="accounts-gateway" data-gateway-status="off"><div class="accounts-group-head"><h4 class="accounts-provider">Home gateway · Off</h4></div><p class="accounts-quiet">Gateway routing is off on ${name}. Workers run direct.</p></section>`;
  const ready = gateway.status === "ready";
  const where = gateway.host === "loopback" ? "on this machine" : gateway.host === "tailnet" ? "on the tailnet" : "";
  const reason = gateway.reason ? html`<p class="accounts-flag" data-testid="gateway-reason">${gateway.reason}. Gateway mode is active; Cassy will not fall back to local logins until the hub is ready.</p>` : "";
  const team = gateway.team_accounts ? html`<p class="accounts-quiet" data-testid="gateway-team">${gateway.team_accounts} Team account${gateway.team_accounts === 1 ? " is" : "s are"} on the hub and not listed; Cassy doesn't use Team.</p>` : "";
  const minutes = gateway.accounts[0]?.recent_minutes;
  const recent = minutes ? ` · last ${minutes >= 120 ? `${Math.round(minutes / 60)} h` : `${minutes} min`}` : "";
  const observed = gateway.accounts.map(account => account.usage_observed_at).filter((at): at is string => Boolean(at)).sort().at(-1);
  const readStamp = observed && gateway.inventory === "ok" ? html` · <span class="accounts-nowrap">read ${readTime(observed)}</span>` : "";
  const lastRead = gateway.last_read_at ? readAge(gateway.last_read_at) : undefined;
  const hubCells = (account: HubAccount): SafeHtml => {
    const windows = Array.isArray(account.windows) ? account.windows : [];
    if (windows.length) {
      const hasNamed = account.provider === "antigravity" || account.provider === "agy"
        || windows.some(window => !STANDARD_WINDOW.test(window.name));
      if (hasNamed) {
        return html`<div class="accounts-cell accounts-span accounts-windows">${trustedHtml(namedReadings(windows, account.usage_observed_at).map(({ name: windowName, reading }) => meterMarkup(reading, { labelled: true, name: windowName })).join(""))}</div>`;
      }
      return html`${trustedHtml(readings(windows, account.usage_observed_at, Date.now(), "hub").map(reading => `<div class="accounts-cell" data-col="${reading.slot}">${meterMarkup(reading, { labelled: true })}</div>`).join(""))}`;
    }
    const noQuotaProvider = account.provider === "xai" || account.provider === "grok";
    return html`<div class="accounts-cell accounts-span"><p class="accounts-quiet">${account.reason ?? (noQuotaProvider ? "Usage not reported" : "No usage reading yet")}</p></div>`;
  };
  const hubRow = (account: HubAccount) => {
    const [label, tone] = HUB_STATE[account.state] ?? ["State unknown", "open"];
    const provider = HARNESS_NAME[harnessOfProvider(account.provider) as keyof typeof HARNESS_NAME] ?? account.provider;
    const plan = account.plan ? html`<span class="accounts-tag">${account.plan}</span>` : "";
    const fused = account.usage_source === "agy_usage" ? html`<span class="accounts-sub">agy usage</span>` : "";
    return html`<li class="accounts-row accounts-hub-row" data-testid="gateway-row" data-hub-state="${account.state}"><div class="accounts-who">${trustedHtml(providerAvatarMarkup({ harness: harnessOfProvider(account.provider), fallback: account.provider.slice(0, 2).toUpperCase(), size: "row" }))}<div class="accounts-name"><strong title="${account.label}">${account.label}</strong><span class="accounts-subline"><span class="status-chip status-chip--${tone}">${label}</span><span class="accounts-sub">${provider}</span>${plan}${fused}<span class="accounts-sub accounts-num">${account.recent_requests} request${account.recent_requests === 1 ? "" : "s"}${account.recent_failed ? html`<span class="accounts-flag"> · ${account.recent_failed} failed</span>` : ""}</span></span></div></div>${hubCells(account)}</li>`;
  };
  const rows = gateway.inventory === "off" ? html`<p class="accounts-quiet">Hub accounts aren't listed: set <code>factory.gateway.dashboard</code> and <code>factory.gateway.dashboard_key_file</code> on ${name}.</p>`
    : gateway.inventory === "unavailable" ? html`<p class="accounts-flag" role="status">Couldn't read the hub's accounts${gateway.inventory_reason ? `: ${gateway.inventory_reason}` : ""}${lastRead ? ` · last ${lastRead}` : ""}.</p>`
    : gateway.accounts.length ? html`<div class="accounts-cols" aria-hidden="true"><span>Hub account${recent}</span><span>5-hour window</span><span>Weekly window</span></div><ul class="accounts-ledger">${gateway.accounts.map(hubRow)}</ul><p class="accounts-quiet" data-testid="gateway-attribution">Which hub account served each request is shown in the hub's own dashboard.</p>` : html`<p class="accounts-quiet">No accounts on the hub.</p>`;
  const routing = off ? html`<p class="accounts-quiet" data-testid="gateway-routing-off">Gateway routing is off on ${name}; its workers run direct. The hub's accounts are listed read-only.</p>`
    : ready ? html`<p class="accounts-quiet" data-testid="gateway-authoritative-note">Authoritative accounts on ${name}${where ? ` (${where})` : ""} · ${gateway.accounts.length} hub account${gateway.accounts.length === 1 ? "" : "s"}${readStamp}</p>` : "";
  const title = off ? "read-only hub inventory" : `${where ? `${where} · ` : ""}authoritative hub accounts; the gateway picks per request`;
  return html`<section class="accounts-gateway" data-testid="accounts-gateway" data-gateway-status="${gateway.status}"${authoritative ? trustedHtml(' data-gateway-authoritative="true"') : ""}><div class="accounts-group-head"><h4 class="accounts-provider" title="${title}">Home gateway · ${off ? "Routing off" : ready ? "Ready" : "Not ready"}</h4></div>${routing}${reason}${rows}${team}</section>`;
}

/** Body-mounted modal: shell redraws do not destroy edits or confirmations. */
export class AccountsSheet {
  private dialog?: HTMLDialogElement;
  private loads = new AbortController();
  private catalogs = new Map<string, AccountsCatalog>();
  private gateways = new Map<string, GatewayInventory>();
  private pending = false;
  private edit?: { machine: AccountsMachine; account: AccountRow; operation: AccountOperation } | { machine: AccountsMachine; cleanup: AccountRow[] };
  /** One editor, moved into the card (or cleanup banner) it acts on. */
  private form!: HTMLFormElement;
  private generation = 0;
  private focusTarget?: { machine: string; account: string };
  private readonly usageChecks: AccountUsageChecks;
  constructor(private readonly host: AccountsHost, private readonly doc: Document = document) {
    this.usageChecks = new AccountUsageChecks((...args) => host.checkUsage(...args), () => this.dialog, () => {
      for (const machine of host.machines()) {
        const body = this.machineBody(machine.id), catalog = this.catalogs.get(machine.id);
        if (body && catalog) this.render(machine, body, catalog);
      }
    });
  }

  open(): void {
    const dialog = this.ensureDialog();
    this.loads.abort(); this.loads = new AbortController(); this.generation++;
    this.usageChecks.reset(); this.clearEditor(); this.catalogs.clear(); this.gateways.clear();
    this.notice("");
    const machines = this.host.machines();
    this.$(".accounts-machines").innerHTML = machines.length ? machines.map(machine => `<section data-machine="${escapeHtml(machine.id)}"><h3 class="accounts-machine">${escapeHtml(machine.label)}</h3><div class="accounts-machine-body">${SKELETON}</div></section>`).join("") : '<p>No paired machines. Pair a machine to see its accounts.</p>';
    openModal(dialog, { fallbackOpener: "#accounts-toggle" });
    for (const machine of machines) void this.load(machine);
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const dialog = this.doc.createElement("dialog");
    dialog.className = "accounts-sheet"; dialog.setAttribute("aria-labelledby", "accounts-title");
    dialog.innerHTML = `<header class="accounts-heading"><div><h2 id="accounts-title">Accounts</h2><p>Logins, usage and where each one lives, on every paired machine.</p></div><button type="button" data-accounts-close aria-label="Close accounts" autofocus>Close</button></header><p class="accounts-notice" role="status" aria-label="Accounts notice" aria-live="polite"></p><div class="accounts-machines"></div><form class="accounts-editor" data-testid="accounts-editor" novalidate hidden><h3></h3><p class="accounts-explanation"></p>${fieldMarkup({ kind: "identifier", id: "accounts-value", name: "value", label: "Confirmation", enter: "done", required: true, fieldClass: "accounts-field" })}<div class="dialog-actions"><button type="button" data-accounts-cancel>Cancel</button><button type="submit" class="primary" data-accounts-confirm>Confirm</button></div></form>`;
    this.doc.body.append(dialog); this.dialog = dialog;
    this.form = dialog.querySelector<HTMLFormElement>(".accounts-editor")!;
    dialog.addEventListener("close", () => { this.usageChecks.reset(); this.loads.abort(); this.generation++; this.clearEditor(); });
    dialog.addEventListener("click", event => {
      if (this.usageChecks.handle(event)) return;
      const button = (event.target as Element).closest<HTMLButtonElement>("button");
      if (!button) return;
      if (button.hasAttribute("data-accounts-close")) dismissModal(dialog);
      if (button.hasAttribute("data-accounts-cancel")) { this.clearEditor(); this.focusRow(); }
      const machine = this.host.machines().find(item => item.id === button.dataset.machine);
      if (button.hasAttribute("data-retry") && machine) void this.load(machine);
      if (button.dataset.grantCommand) void this.host.copy(button.dataset.grantCommand).then(() => this.notice("Command copied. Run it on the machine, then open the link it prints here."), () => this.notice("Could not copy. Select the displayed command to copy it."));
      const account = machine && this.catalogs.get(machine.id)?.accounts.find(row => row.key === button.dataset.account);
      if (account && machine && button.dataset.operation && !this.pending) this.begin(machine, account, button.dataset.operation as AccountOperation);
      if (machine && button.hasAttribute("data-cleanup") && !this.pending) this.beginCleanup(machine);
      if (account && machine && button.hasAttribute("data-login")) {
        if (account.provider === "grok" || account.provider === "antigravity") return;
        void this.host.copy(accountLoginCommand(account.provider, account.name)).then(() => this.notice("Login command copied. Run it on the named machine."), () => this.notice("Could not copy. Select the displayed command to copy it."));
      }
    });
    fieldFeedback(this.input());
    bindForm(this.form, () => { void this.submit(); });
    // Escape cancels the confirmation, not the whole sheet.
    this.form.addEventListener("keydown", event => {
      if (event.key !== "Escape" || isComposingKey(event) || !this.edit || this.pending) return;
      event.preventDefault(); event.stopPropagation();
      this.clearEditor(); this.focusRow();
    });
    return dialog;
  }

  private $<T extends HTMLElement = HTMLElement>(selector: string): T { return this.dialog!.querySelector<T>(selector)!; }
  private editor(): HTMLFormElement { return this.form; }
  private input(): HTMLInputElement { return this.form.elements.namedItem("value") as HTMLInputElement; }
  private clearEditor(): void {
    this.edit = undefined;
    const form = this.editor(); form.hidden = true;
    this.input().value = "";
    fieldFeedback(this.input()).clear();
    form.querySelector("h3")!.textContent = "";
    form.querySelector(".accounts-explanation")!.textContent = "";
    this.placeEditor();
  }
  /** Keep the editor inside the card, or right under the cleanup banner, it acts on, across redraws. */
  private placeEditor(): void {
    const form = this.form, dialog = this.dialog!;
    const focused = form.contains(this.doc.activeElement);
    let anchor: Element | null | undefined;
    let banner: Element | null | undefined;
    if (this.edit) {
      const body = this.machineBody(this.edit.machine.id);
      // The banner is a flex row and the dialog form a zero-intrinsic-width grid (styles.css `dialog form`), so inside it the form collapses to a sliver: sit beside it.
      if ("cleanup" in this.edit) banner = body?.querySelector(".accounts-cleanup-banner");
      else {
        const key = this.edit.account.key;
        anchor = [...body?.querySelectorAll<HTMLElement>("[data-account-key]") ?? []].find(node => node.dataset.accountKey === key);
      }
    }
    if (banner) { if (form.previousElementSibling !== banner) banner.after(form); }
    else if (anchor) { if (form.parentElement !== anchor) anchor.append(form); }
    else if (form.parentElement !== dialog) dialog.append(form);
    if (focused && !form.contains(this.doc.activeElement)) this.input().focus();
  }
  private render(machine: AccountsMachine, body: HTMLElement, catalog: AccountsCatalog): void {
    body.innerHTML = this.rows(machine, catalog); fillMeters(body); this.placeEditor();
    for (const row of body.querySelectorAll<HTMLElement>(".accounts-more")) {
      const trigger = row.querySelector<HTMLButtonElement>(".accounts-more-toggle")!;
      const popup = row.querySelector<HTMLElement>(".accounts-menu-popup")!;
      const list = menuList(popup.querySelector<HTMLElement>(".accounts-menu")!);
      let stopWatching: (() => void) | undefined;
      const close = (restore: boolean) => {
        stopWatching?.();
        popup.hidden = true;
        if (restore) trigger.focus({ preventScroll: true });
      };
      menuButton(trigger, false, (enter, forceOpen) => {
        if (!popup.hidden) { if (forceOpen) list.focus(enter); else close(true); return; }
        popup.hidden = false;
        list.refresh();
        stopWatching = watchMenu(popup, trigger, close);
        if (enter) list.focus(enter);
      });
      popup.addEventListener("click", (event) => {
        if ((event.target as Element).closest("button:not(:disabled)")) close(true);
      }, { capture: true });
    }
  }
  private notice(text: string): void { this.$(".accounts-notice").textContent = text; }
  private machineBody(id: string): HTMLElement | undefined {
    return [...this.dialog!.querySelectorAll<HTMLElement>("[data-machine]")].find(node => node.tagName === "SECTION" && node.dataset.machine === id)?.querySelector<HTMLElement>(".accounts-machine-body") ?? undefined;
  }

  private async load(machine: AccountsMachine): Promise<void> {
    const signal = this.loads.signal;
    const generation = this.generation;
    const body = this.machineBody(machine.id);
    if (!body) return;
    if (!machine.scopes.includes("machine-read")) { body.innerHTML = '<p>Account listing needs machine read access. Update this machine’s pairing.</p>'; return; }
    body.innerHTML = SKELETON;
    void this.host.gateway(machine.id, signal).then(inventory => {
      if (signal.aborted || generation !== this.generation) return;
      this.gateways.set(machine.id, inventory);
      const catalog = this.catalogs.get(machine.id), current = this.machineBody(machine.id);
      if (catalog && current) this.render(machine, current, catalog);
    }, () => undefined);
    try {
      const catalog = await this.host.list(machine.id, signal);
      if (signal.aborted || generation !== this.generation) return;
      this.catalogs.set(machine.id, catalog);
      this.render(machine, body, catalog);
      // Every loaded machine re-draws, so a login shared with this one says where else it lives.
      for (const other of this.host.machines()) {
        const otherCatalog = this.catalogs.get(other.id), otherBody = this.machineBody(other.id);
        if (other.id !== machine.id && otherCatalog && otherBody) this.render(other, otherBody, otherCatalog);
      }
    } catch {
      if (signal.aborted || generation !== this.generation) return;
      body.innerHTML = `<p role="alert">Could not load accounts on ${escapeHtml(machine.label)}.</p><button type="button" data-retry data-machine="${escapeHtml(machine.id)}">Try again<span class="sr-only"> on ${escapeHtml(machine.label)}</span></button>`;
    }
  }

  private rows(machine: AccountsMachine, catalog: AccountsCatalog): string {
    const gatewayData = this.gateways.get(machine.id);
    const gatewayAuthoritative = gatewayIsEnabled(gatewayData, catalog);
    const gateway = gatewaySection(machine, gatewayData);
    const manage = machine.scopes.includes("factory-manage");
    if (!catalog.accounts.length) {
      if (gatewayAuthoritative) return `${gateway}${manage ? "" : this.grantCallout(machine)}`;
      return `<p class="accounts-quiet">No accounts on this machine.</p>${gateway}`;
    }
    const cleanup = gatewayAuthoritative ? [] : catalog.accounts.filter(needsCleanup);
    const observed = catalog.accounts.map(row => row.usage_observed_at).filter((at): at is string => Boolean(at)).sort().at(-1);
    const why = manage ? "" : "Needs manage access on this machine";
    const source = catalog.quota_source;
    const from = source?.state === "hub" ? " · from the hub" : "";
    const lastRead = source?.last_read_at ? readAge(source.last_read_at) : undefined;
    const unreachable = source?.state === "unreachable" ? `<p class="accounts-flag" data-testid="accounts-hub-unreachable" role="status">Hub unreachable${lastRead ? ` · last ${escapeHtml(lastRead)}` : ""}. Usage is hidden until it answers.</p>` : "";
    const banner = cleanup.length ? `<div class="accounts-cleanup-banner" data-testid="accounts-cleanup-banner" role="note"><p><strong>${cleanup.length} to clean up</strong> · stale logins and duplicates</p><button type="button" data-cleanup data-machine="${escapeHtml(machine.id)}"${why ? ` disabled title="${escapeHtml(why)}"` : ""}>Clean up<span class="sr-only"> on ${escapeHtml(machine.label)}</span></button></div>` : "";
    const summaryLine = gatewayAuthoritative
      ? `<p class="accounts-quiet">Local profiles (unused in gateway mode) · ${catalog.accounts.length} on disk</p>`
      : `<p class="accounts-quiet">${catalog.accounts.length} account${catalog.accounts.length === 1 ? "" : "s"}${from}${observed && source?.state !== "unreachable" ? ` · <span class="accounts-nowrap">read ${escapeHtml(readTime(observed))}</span>` : ""}</p>`;
    const summary = `<div class="accounts-summary" data-quota-source="${escapeHtml(source?.state ?? "off")}">${summaryLine}${banner}${gatewayAuthoritative ? "" : unreachable}</div>`;
    const groups = PROVIDERS.map(([provider]) => {
      const listed = catalog.accounts.filter(row => row.provider === provider);
      if (!listed.length) return "";
      const next = gatewayAuthoritative ? undefined : recommended(listed);
      const accounts = listed.sort((a, b) => Number(!gatewayAuthoritative && needsCleanup(a)) - Number(!gatewayAuthoritative && needsCleanup(b)) || a.display_name.localeCompare(b.display_name) || a.name.localeCompare(b.name));
      const shown = new Map(accounts.map(account => [account, this.shown(machine, account)]));
      const usable = accounts.filter(row => row.login_state === "logged_in" && !row.disabled && !row.duplicate_of);
      const reason = next ? pickReason({ name: next.display_name, list: shown.get(next)! }, usable.filter(row => row !== next).map(row => ({ name: row.display_name, list: shown.get(row)!, exclusion: exclusionText(row.exclusion) }))) : undefined;
      return `<section class="accounts-provider-group"><h4 class="accounts-provider">${PROVIDER_NAME[provider]} · ${accounts.length}</h4><ul class="accounts-ledger">${accounts.map(account => this.card(machine, account, manage, catalog.accounts, account === next, shown.get(account)!, account === next ? reason : undefined, gatewayAuthoritative)).join("")}</ul></section>`;
    }).join("");
    const cols = `<div class="accounts-cols" aria-hidden="true"><span>Account</span><span>5-hour window</span><span>Weekly window</span></div>`;
    if (gatewayAuthoritative) {
      return `${gateway}<div class="accounts-local-secondary" data-testid="accounts-local-secondary">${summary}${cols}${groups}</div>${manage ? "" : this.grantCallout(machine)}`;
    }
    return `${summary}${cols}${groups}${gateway}${manage ? "" : this.grantCallout(machine)}`;
  }

  private antigravityCells(account: AccountRow): string {
    if (!account.windows.length) return `<div class="accounts-cell accounts-span"><p class="accounts-quiet" data-testid="antigravity-unavailable">Not read · ${escapeHtml(account.reason ?? "Antigravity usage is unavailable.")}</p></div>`;
    return `<div class="accounts-cell accounts-span accounts-windows">${namedReadings(account.windows, account.usage_observed_at).map(({ name, reading }) => meterMarkup(reading, { labelled: true, name })).join("")}</div>`;
  }

  /** DESIGN.md: read-only pairings see the actions and exactly how to unlock them. */
  private grantCallout(machine: AccountsMachine): string {
    const command = scopeGrantCommand(this.doc.defaultView?.location.origin ?? "", machine.scopes, FACTORY_MANAGE_SCOPE);
    return `<div class="accounts-grant" data-testid="accounts-grant" role="note"><p><strong>Read-only on ${escapeHtml(machine.label)}.</strong> Removing, disabling, renaming and choosing the default need manage access. Run this on ${escapeHtml(machine.label)}, then open the link it prints here:</p><div class="accounts-login"><code>${escapeHtml(command)}</code><button type="button" data-grant-command="${escapeHtml(command)}">Copy command<span class="sr-only"> for ${escapeHtml(machine.label)}</span></button></div></div>`;
  }

  /** The readings a row draws: an explicit check's, else the listed ones. Both come from the same reader. */
  private shown(machine: AccountsMachine, account: AccountRow): WindowReading[] {
    const checked = this.usageChecks.result(machine.id, account.key);
    return checked ? readings(checked.windows, checked.observed_at, Date.now(), checked.usage_source, checked.usage_last_read_at)
      : readings(account.windows, account.usage_observed_at, Date.now(), account.usage_source, this.catalogs.get(machine.id)?.quota_source?.last_read_at);
  }

  /** Other paired machines holding the same login, by provider and login name. */
  private elsewhere(machine: AccountsMachine, account: AccountRow): string[] {
    if (oneAccount(account) || account.duplicate_of) return [];
    return this.host.machines().filter(other => other.id !== machine.id && this.catalogs.get(other.id)?.accounts.some(row => row.provider === account.provider && row.display_name === account.display_name && !row.duplicate_of)).map(other => other.label);
  }

  /** One ledger row: identity and actions, then the two windows on the shared grid. */
  private card(machine: AccountsMachine, account: AccountRow, manage: boolean, accounts: readonly AccountRow[], next: boolean, shown: WindowReading[], reason: PickReason | undefined, gatewayAuthoritative: boolean): string {
    const attrs = `data-machine="${escapeHtml(machine.id)}" data-account="${escapeHtml(account.key)}"`;
    const grok = account.provider === "grok", antigravity = account.provider === "antigravity";
    const checked = this.usageChecks.result(machine.id, account.key);
    const lookalike = harnessLookalike(account) ? ` · ${PROVIDER_NAME[account.provider]} profile` : "";
    const flag = !gatewayAuthoritative && !account.duplicate_of && account.login_state === "stale_login" ? `<span class="accounts-flag">Stale login</span>` : "";
    const nextTag = next ? `<span class="accounts-next" data-testid="account-next"${reason?.reset ? ` data-reset="${reason.reset}"` : ""} title="${escapeHtml(reason?.text ?? "")}">Recommended</span>` : "";
    const lowTag = !reason ? "" : reason.low ? `<span class="accounts-flag accounts-why" data-testid="account-low-pick">${escapeHtml(reason.text)}</span>` : `<span class="accounts-sub accounts-why" data-testid="account-pick-reason">${escapeHtml(reason.text)}</span>`;
    const others = this.elsewhere(machine, account);
    const lives = others.length ? `<span class="accounts-sub" data-testid="account-elsewhere">also on ${escapeHtml(others.join(", "))}</span>` : "";
    const profile = account.name !== account.display_name && !oneAccount(account) ? `<code class="accounts-sub" title="${escapeHtml(account.location ?? account.key)} on ${escapeHtml(machine.label)}">${escapeHtml(account.name)}</code>` : "";
    const skipped = !next && account.login_state === "logged_in" ? exclusionText(account.exclusion) : undefined;
    const skip = skipped && !account.duplicate_of ? `<span class="accounts-sub accounts-why" data-testid="account-exclusion">${escapeHtml(skipped)}</span>` : "";
    const sub = [nextTag, account.is_default ? `<span class="accounts-tag">Default</span>` : "", account.disabled ? `<span class="accounts-tag">Disabled</span>` : "", lowTag, skip, flag, profile, lives].filter(Boolean).join("");
    const operations = (Object.keys(ACTIONS) as AccountOperation[]).filter(op => op !== (account.disabled ? "disable" : "enable"));
    const button = (op: AccountOperation) => {
      const reason = !manage ? "Needs manage access on this machine" : account.capabilities[op];
      return `<button type="button" ${attrs} data-operation="${op}"${this.pending || reason !== null ? ` disabled title="${escapeHtml(reason ?? "Unavailable")}"` : ""}>${ACTIONS[op]}</button>`;
    };
    const reasons = [...new Set([account.capabilities.remove, account.capabilities.rename].filter(Boolean))].join(" · ");
    const label = `More actions for ${escapeHtml(account.display_name)}`;
    const menuTriggerId = `accounts-more:${encodeURIComponent(machine.id)}:${encodeURIComponent(account.key)}`;
    const actions = grok || antigravity ? "" : `<div class="accounts-actions" role="group" aria-label="Actions for ${escapeHtml(account.display_name)}">${this.usageChecks.markup(machine.id, account.key)}<div class="accounts-more" data-testid="account-actions"><button type="button" id="${menuTriggerId}" class="accounts-more-toggle" ${menuButtonAttributes} aria-label="${label}" title="More actions">⋯</button><div class="accounts-menu-popup" hidden><div class="accounts-menu" role="menu" aria-labelledby="${menuTriggerId}">${this.usageChecks.markup(machine.id, account.key, "menu")}${operations.map(button).join("")}</div>${reasons ? `<p class="accounts-quiet" data-testid="accounts-readonly">${escapeHtml(reasons)}</p>` : ""}</div></div></div>`;
    const loggedIn = account.login_state === "logged_in";
    const cells = grok ? `<div class="accounts-cell accounts-span"><p class="accounts-quiet" data-testid="accounts-readonly">Grok uses one account and doesn't report usage.</p></div>`
      : account.provider === "antigravity" ? this.antigravityCells(account)
      : !loggedIn && !checked ? (gatewayAuthoritative
        ? `<div class="accounts-cell accounts-span"><p class="accounts-quiet">Local OAuth unused while gateway is on</p></div>`
        : `<div class="accounts-cell accounts-span"><p class="accounts-quiet">Not read · ${account.login_state === "stale_login" ? "stale login" : "logged out"}</p><div class="accounts-login"><code>${escapeHtml(accountLoginCommand(account.provider, account.name))}</code><button type="button" ${attrs} data-login aria-label="Copy login command for ${escapeHtml(account.display_name)}">Copy</button></div></div>`)
      : account.duplicate_of ? `<div class="accounts-cell accounts-span accounts-duplicate"><p class="accounts-quiet" data-duplicate-of>Same login as ${duplicateName(account.duplicate_of, accounts)}</p>${grok ? "" : button("remove")}</div>`
      : shown.every(reading => reading.kind === "off_hub") ? `<div class="accounts-cell accounts-span" data-testid="account-not-on-hub"><p class="accounts-quiet">${NOT_ON_HUB}</p></div>`
      : checked && shown.every(reading => reading.kind === "unreachable") ? `<div class="accounts-cell accounts-span" data-testid="account-hub-unreachable"><p class="accounts-quiet accounts-flag">${escapeHtml(unreachableLine(shown))}</p></div>`
      : shown.map(reading => `<div class="accounts-cell" data-col="${reading.slot}">${meterMarkup(reading, { labelled: true })}</div>`).join("");
    const highlightCleanup = !gatewayAuthoritative && needsCleanup(account);
    return `<li class="accounts-row${highlightCleanup ? " needs-cleanup" : ""}" data-testid="account-row" data-account-key="${escapeHtml(account.key)}" data-login-state="${escapeHtml(account.login_state)}"><div class="accounts-who">${providerAvatarMarkup({ harness: harnessOfProvider(account.provider), fallback: account.provider.slice(0, 2).toUpperCase(), size: "row" })}<div class="accounts-name"><strong title="${escapeHtml(account.location ? `${account.location} on ${machine.label}` : account.key)}">${escapeHtml(account.display_name)}</strong><span class="sr-only"> (${escapeHtml(account.key)})${lookalike}</span><span class="accounts-subline">${sub}</span></div>${actions}</div>${cells}</li>`;
  }

  private begin(machine: AccountsMachine, account: AccountRow, operation: AccountOperation): void {
    if (!machine.scopes.includes("factory-manage") || account.capabilities[operation] !== null) return;
    this.focusTarget = { machine: machine.id, account: account.key };
    if (operation === "enable" || operation === "set_default") { void this.mutate(machine, [{ operation, account: account.key }]); return; }
    this.edit = { machine, account, operation };
    const form = this.editor(); form.hidden = false;
    form.querySelector("h3")!.textContent = `${ACTIONS[operation]} ${account.display_name}`;
    const rename = operation === "rename";
    form.querySelector(".accounts-explanation")!.textContent = operation === "remove" ? `Permanently remove ${account.key} on ${machine.label}. Shared base items stay intact. Active and main accounts are protected.` : operation === "disable" ? `Exclude ${account.key} from automatic selection. The login stays available for manual selection.` : `Choose a new alias for ${account.key} on ${machine.label}. Active and main accounts are protected.`;
    form.querySelector(".field-label span")!.textContent = rename ? "New account alias" : `Type ${account.key} to ${CONFIRM_VERB[operation] ?? "confirm"} it`;
    const input = this.input();
    input.value = rename ? account.name : "";
    this.placeEditor(); fieldFeedback(input).clear();
    input.focus(); input.select();
  }

  /** One confirmation removes every stale or duplicate copy this pairing may remove. */
  private beginCleanup(machine: AccountsMachine): void {
    const cleanup = (this.catalogs.get(machine.id)?.accounts ?? []).filter(row => needsCleanup(row) && row.capabilities.remove === null);
    if (!machine.scopes.includes("factory-manage") || !cleanup.length) return;
    this.focusTarget = undefined;
    this.edit = { machine, cleanup };
    const form = this.editor(); form.hidden = false;
    form.querySelector("h3")!.textContent = `Clean up ${cleanup.length} account${cleanup.length === 1 ? "" : "s"} on ${machine.label}`;
    form.querySelector(".accounts-explanation")!.textContent = `Permanently remove ${cleanup.map(row => row.display_name).join(", ")}. The accounts they duplicate stay; shared base items stay intact.`;
    form.querySelector(".field-label span")!.textContent = `Type ${CLEANUP_WORD} to remove them`;
    this.input().value = "";
    this.placeEditor(); fieldFeedback(this.input()).clear();
    this.input().focus();
  }

  private async submit(): Promise<void> {
    if (!this.edit || this.pending) return;
    const input = this.input();
    const expected = "cleanup" in this.edit ? CLEANUP_WORD : this.edit.operation === "rename" ? undefined : this.edit.account.key;
    if (expected === undefined ? !input.value.trim() : input.value !== expected) {
      fieldFeedback(input).show(expected === undefined ? "Enter a new account alias." : `Type ${expected} exactly.`);
      return;
    }
    if ("cleanup" in this.edit) {
      await this.mutate(this.edit.machine, this.edit.cleanup.map(row => ({ operation: "remove" as const, account: row.key, confirmation: row.key })));
      return;
    }
    const { machine, account, operation } = this.edit;
    await this.mutate(machine, [{ operation, account: account.key, ...(operation === "rename" ? { new_name: input.value } : { confirmation: input.value }) }]);
  }

  private async mutate(machine: AccountsMachine, changes: readonly AccountChange[]): Promise<void> {
    this.pending = true;
    const generation = this.generation;
    this.dialog!.querySelectorAll<HTMLButtonElement>("[data-operation], .accounts-editor button").forEach(button => button.disabled = true);
    this.notice("Changing account…");
    let success = false;
    try { for (const change of changes) await this.host.change(machine.id, change); success = true; }
    catch { /* A refusal may follow a partial disk change: always invalidate. */ }
    this.host.changed(machine.id);
    this.pending = false;
    this.editor().querySelectorAll<HTMLButtonElement>("button").forEach(button => button.disabled = false);
    if (generation !== this.generation || !this.dialog?.open) {
      if (this.dialog?.open) for (const current of this.host.machines()) void this.load(current);
      return;
    }
    this.clearEditor();
    this.editor().querySelectorAll<HTMLButtonElement>("button").forEach(button => button.disabled = false);
    this.notice(success ? (changes.length > 1 ? `Removed ${changes.length} accounts.` : "Account updated.") : "Could not verify the complete change. The list has been refreshed; check the account on the machine before trying again.");
    // Re-render all rows to restore their capability-derived disabled states.
    for (const [id, catalog] of this.catalogs) {
      const current = this.host.machines().find(item => item.id === id);
      if (current) { const body = this.machineBody(id); if (body) this.render(current, body, catalog); }
    }
    await this.load(machine); this.focusRow();
  }
  private focusRow(): void {
    const target = [...this.dialog!.querySelectorAll<HTMLElement>("[data-account-key]")].find(row => row.closest("section[data-machine]")?.getAttribute("data-machine") === this.focusTarget?.machine && row.dataset.accountKey === this.focusTarget?.account);
    (target?.querySelector<HTMLButtonElement>(".accounts-more-toggle") ?? this.$<HTMLButtonElement>("[data-accounts-close]")).focus();
  }
}
