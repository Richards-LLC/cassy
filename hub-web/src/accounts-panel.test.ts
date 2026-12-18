// @vitest-environment jsdom
import { beforeAll, afterEach, expect, it, vi } from "vitest";
import { AccountsSheet, type AccountsHost } from "./accounts-panel";
import { readings } from "./account-meters";
import { accountTime, type AccountRow, type AccountOperation, type AccountsCatalog, type GatewayInventory } from "./accounts-model";
const row: AccountRow = { key: "claude:spare", provider: "claude", name: "spare", display_name: "hello@example.test", login_state: "stale_login", disabled: false, duplicate_of: null, is_default: false, recommendation: null, windows: [], usage_observed_at: null, capabilities: { remove: null, disable: null, enable: "Already enabled", rename: null, set_default: null } };
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function() { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function() { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.body.innerHTML = ""; vi.restoreAllMocks(); });
const settle = async () => {
  await vi.waitFor(() => {
    expect(document.querySelector('.accounts-machine-body > [role="status"]')).toBeNull();
  });
};
function setup(manage = true, account = row, list: AccountsHost["list"] = async () => ({ accounts: [account] }), gateway: AccountsHost["gateway"] = async () => { throw new Error("404"); }) {
  const host: AccountsHost = {
    machines: () => [{ id: "linux", label: "Soundwave", scopes: manage ? ["machine-read", "factory-manage"] : ["machine-read"] }],
    checkUsage: vi.fn(), list: vi.fn(list), gateway: vi.fn(gateway), change: vi.fn(async () => {}), changed: vi.fn(), copy: vi.fn(async () => {}),
  };
  const sheet = new AccountsSheet(host); sheet.open();
  return { sheet, host };
}
function click(selector: string) { document.querySelector<HTMLButtonElement>(selector)!.click(); }

it("shows read-only pairings their disabled actions and the exact manage-access command", async () => {
  let completeListing!: (catalog: AccountsCatalog) => void;
  const listing = new Promise<AccountsCatalog>(resolve => { completeListing = resolve; });
  const { host } = setup(false, row, () => listing);
  expect(document.body.textContent).toBeTruthy();
  const loaded = settle();
  completeListing({ accounts: [row] });
  await loaded;

  expect(document.body.textContent).toBeTruthy();
  const operations = [...document.querySelectorAll<HTMLButtonElement>("[data-operation]")];
  expect(operations.map(button => button.dataset.operation)).toEqual(["set_default", "rename", "disable", "remove"]);
  expect(operations.every(button => button.disabled && Boolean(button.title))).toBe(true);
  click("[data-grant-command]"); await settle();
  expect(host.copy).toHaveBeenCalledWith(`cas hub pair --origin ${location.origin} --scopes machine:read,factory:manage`);
  click("[data-login]"); await settle();
  expect(host.copy).toHaveBeenCalledWith("cas claude login spare");
  click("[data-accounts-close]"); expect(document.querySelector("dialog")!.open).toBe(false);
});

// Plain literal tables: the worker stability check derives each row from the source.
it.each(["remove", "disable", "rename", "enable", "set_default"])("performs %s with required confirmation and invalidates New session", async (name: string) => {
  const operation = name as AccountOperation;
  const { host, sheet } = setup(true, operation === "enable" ? { ...row, disabled: true, capabilities: { ...row.capabilities, enable: null, disable: "Already disabled" } } : row);
  await settle();
  click(`[data-operation="${operation}"]`);
  if (["remove", "disable", "rename"].includes(operation)) {
    expect(host.change).not.toHaveBeenCalled();
    const input = document.querySelector<HTMLInputElement>(".accounts-editor input")!;
    const confirm = document.querySelector<HTMLButtonElement>("[data-accounts-confirm]")!;
    if (operation === "remove") {
      expect(input.closest(".accounts-row")!.querySelector(`[data-account="${row.key}"]`)).not.toBeNull();
      expect(input.required).toBe(true);
      expect([input.getAttribute("autocapitalize"), input.getAttribute("autocorrect")]).toEqual(["none", "off"]);
      expect(confirm.disabled).toBe(false);
      input.value = "cancelled confirmation";
      click("[data-accounts-cancel]");
      expect(input.value).toBe("");
      expect(document.querySelector(".accounts-editor h3")!.textContent).toBe("");
      expect(document.querySelector(".accounts-explanation")!.textContent).toBe("");
      expect(document.activeElement).toBe(document.querySelector('[data-testid="account-actions"] > button'));
      expect(host.change).not.toHaveBeenCalled();
      click('[data-operation="remove"]');
      input.value = "closed confirmation";
      click("[data-accounts-close]");
      expect(input.value).toBe("");
      sheet.open(); await settle();
      click('[data-operation="remove"]');
    }
    if (operation !== "rename") {
      input.value = row.key.toUpperCase();
      confirm.click();
      expect(host.change).not.toHaveBeenCalled();
      expect(input.getAttribute("aria-invalid")).toBe("true");
    }
    input.value = operation === "rename" ? "renamed" : row.key;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(confirm.disabled).toBe(false);
    document.querySelector(".accounts-editor")!.dispatchEvent(new Event("submit", { cancelable: true }));
  }
  await settle();
  expect(host.change).toHaveBeenCalledWith("linux", expect.objectContaining({ operation, account: row.key }));
  expect(host.changed).toHaveBeenCalledWith("linux");
  expect(host.list).toHaveBeenCalledTimes(operation === "remove" ? 3 : 2);
  expect(document.body.textContent).toBeTruthy();
  expect(document.querySelector<HTMLInputElement>(".accounts-editor input")!.value).toBe("");
  expect(document.querySelector(".accounts-editor h3")!.textContent).toBe("");
  expect(document.querySelector(".accounts-explanation")!.textContent).toBe("");
});

it("keeps other machines readable, retries failures, and refreshes after an uncertain mutation", async () => {
  const { host, sheet } = setup();
  vi.mocked(host.list).mockRejectedValueOnce(new Error("offline"));
  host.machines = () => [{ id: "linux", label: "Soundwave", scopes: ["machine-read", "factory-manage"] }, { id: "mac", label: "Prowl", scopes: ["machine-read"] }];
  sheet.open(); await settle();
  expect(document.body.textContent).toContain("Soundwave");
  expect(document.querySelector('section[data-machine="mac"]')!.textContent).toContain(row.display_name);
  click("[data-retry]"); await settle();
  vi.mocked(host.change).mockRejectedValue(new Error("partial change"));
  click('[data-operation="set_default"]'); await settle();
  expect(host.changed).toHaveBeenCalledWith("linux");
  expect(document.body.textContent).toBeTruthy();
});

it("groups by provider in headroom order, says where each lives, and cleans up stale duplicates in one confirmation", async () => {
  const healthy: AccountRow = { ...row, key: "claude:work", name: "work", display_name: "work@example.test", location: "~/.claude-work", login_state: "logged_in", windows: [{ name: "weekly", used_percent: 38, resets_at: "2099-11-02T18:20:00Z" }] };
  const duplicate: AccountRow = { ...row, key: "claude:main", name: "main", location: "~/.claude", duplicate_of: "claude:work", is_default: false };
  const tight: AccountRow = { ...healthy, key: "claude:tight", name: "tight", display_name: "tight@example.test", location: "~/.claude-tight", windows: [{ name: "weekly", used_percent: 95, resets_at: "2099-11-02T18:20:00Z" }] };
  // cas-b2e9: a protected main duplicate is never offered for cleanup.
  const protectedMain: AccountRow = { ...duplicate, key: "claude:default", name: "default", location: "~/.claude", capabilities: { ...row.capabilities, remove: "The main account is protected" } };
  const { host, sheet } = setup(true, healthy);
  vi.mocked(host.list).mockResolvedValue({ accounts: [duplicate, tight, healthy, protectedMain] });
  sheet.open(); await settle();
  // One ledger per provider in one stable order: by name, removable cleanup rows last.
  const groups = [...document.querySelectorAll(".accounts-provider-group")];
  expect(groups).toHaveLength(1);
  expect([...groups[0]!.querySelectorAll<HTMLElement>("[data-account-key]")].map(row => row.dataset.accountKey)).toEqual([protectedMain.key, tight.key, healthy.key, duplicate.key]);
  for (const line of document.querySelectorAll("[data-duplicate-of]")) expect(line.textContent).not.toContain(healthy.key);
  expect(groups[0]!.querySelector('[data-testid="account-meter"][data-tone="crit"]')).not.toBeNull();
  expect(groups[0]!.querySelector(`[data-account-key="${healthy.key}"] [title^="~/.claude-work"]`)).not.toBeNull();
  expect(groups[0]!.querySelector(`[data-account-key="${healthy.key}"] [data-testid="account-meter"][data-window="week"]`)!.getAttribute("data-left")).toBe("62");
  click("[data-cleanup]");
  // The shared dialog form is a zero-intrinsic-width grid container; inside the banner's flex row it was squeezed to a sliver.
  const editor = document.querySelector(".accounts-editor")!;
  expect(editor.closest(".accounts-cleanup-banner")).toBeNull();
  expect(editor.previousElementSibling).toBe(document.querySelector(".accounts-cleanup-banner"));
  const input = document.querySelector<HTMLInputElement>(".accounts-editor input")!;
  input.value = "clean up"; input.dispatchEvent(new Event("input"));
  document.querySelector(".accounts-editor")!.dispatchEvent(new Event("submit", { cancelable: true }));
  await settle();
  expect(host.change).toHaveBeenCalledExactlyOnceWith("linux", { operation: "remove", account: "claude:main", confirmation: "claude:main" });
  expect(document.body.textContent).toBeTruthy();
});

it("formats reset and observation times locally in 12-hour form and clears expired capacity", () => {
  const now = new Date("2026-10-28T16:00:00Z").getTime();
  // The production renderer's readings: a coming reset keeps its number and 12-hour time.
  const week = readings([{ name: "weekly", used_percent: 38, resets_at: "2026-10-29T16:20:00Z" }], "2026-10-28T15:30:00Z", now)[1]!;
  expect(week).toMatchObject({ slot: "week", kind: "live", left: 62, reset: accountTime("2026-10-29T16:20:00Z") });
  // cas-eae3: a reset already past is a stale fact, not a number or a time to show.
  expect(readings([{ name: "weekly", used_percent: 38, resets_at: "2026-10-27T16:00:00Z" }], "2026-10-26T16:00:00Z", now)[1]).toEqual({ slot: "week", kind: "reset" });
  const zone = process.env.TZ;
  try { process.env.TZ = "America/New_York"; expect(accountTime("2026-10-29T17:10:00Z")).toMatch(/1:10\sPM ET$/); }
  finally { if (zone === undefined) delete process.env.TZ; else process.env.TZ = zone; }
});


it("shows the Codex alias and valid login help when identity metadata is unavailable", async () => {
  const { host } = setup(false, { ...row, key: "codex:work", provider: "codex", name: "work", display_name: "work", login_state: "unknown" });
  await settle();
  expect(document.querySelector(".accounts-name strong")!.textContent).toBe("work");
  expect(document.body.textContent).toContain("codex:work");
  click("[data-login]"); await settle();
  expect(host.copy).toHaveBeenCalledWith("cas codex login work");
});

it.each(["claude", "codex"])("rechecks %s usage without management or switching, with dated snapshots and retry", async (name: string) => {
  const provider = name as "claude" | "codex";
  const account = { ...row, key: `${provider}:spare`, provider, login_state: "logged_in" as const };
  const { host } = setup(false, account);
  const at = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const check = vi.fn().mockResolvedValue({ checked_at: at(0), observed_at: at(-10), source: "native snapshot", reason: "Snapshot is stale; open a session on this account to refresh.", windows: [{ name: "5h", used_percent: 23, resets_at: at(120) }, { name: "weekly", used_percent: 44, resets_at: at(3 * 1440) }] });
  Object.assign(host, { checkUsage: check });
  await settle();
  const button = () => document.querySelector<HTMLButtonElement>('[data-testid="account-refresh"]')!;
  expect(button()).not.toBeNull(); button().click();
  await vi.waitFor(() => expect(document.querySelector('[data-testid="account-meter"][data-window="5h"]')?.getAttribute("data-left")).toBe("77"));
  expect(check).toHaveBeenCalledWith("linux", `${provider}:spare`, expect.any(AbortSignal));
  expect(document.querySelector('[data-testid="account-meter"][data-window="week"]')!.getAttribute("data-left")).toBe("56");
  expect(document.querySelector('[data-testid="account-usage-status"]')!.textContent).toContain(check.mock.results[0] ? "Snapshot is stale" : "");
  expect(host.change).not.toHaveBeenCalled(); expect(host.changed).not.toHaveBeenCalled();
  check.mockRejectedValueOnce(Object.assign(new Error("GET usage failed (429)"), { status: 429 })); button().click();
  await vi.waitFor(() => expect(document.body.textContent).toBeTruthy());
  expect(button().disabled).toBe(false);
});

it("lists hub accounts apart from native profiles, read-only, and only when the machine has a hub", async () => {
  const hub: GatewayInventory = { status: "unavailable", reason: "hub unreachable", host: "loopback", inventory: "ok", team_accounts: 1,
    accounts: [{ provider: "claude", label: "hel***@example.test", state: "active", recent_requests: 6, recent_failed: 1, recent_minutes: 200 }, { provider: "codex", label: "pro***@example.test", state: "disabled", recent_requests: 0, recent_failed: 0 }] };
  // An older hub's catch-all `{}` must not take the native ledger down with it (lane CI HUB-J13).
  // No route or an unknown answer draws nothing; a machine with no hub says so; a configured hub lists its accounts.
  for (const [gateway, shown] of [[async () => { throw new Error("404"); }, undefined], [async () => ({}) as GatewayInventory, undefined], [async () => ({ ...hub, status: "off" as const, inventory: "off" as const, accounts: [] }), "off"], [async () => hub, "unavailable"], [async () => ({ ...hub, status: "off" as const, reason: undefined }), "off-listed"]] as const) {
    setup(true, row, undefined, gateway);
    await settle();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(document.querySelector('.accounts-row[data-login-state="stale_login"]')).not.toBeNull();
    const section = document.querySelector<HTMLElement>('[data-testid="accounts-gateway"]');
    expect(section?.dataset.gatewayStatus).toBe(shown === "off-listed" ? "off" : shown);
    // A dashboard-only machine (routing off) still lists the hub's accounts, read-only.
    if (section && shown === "off-listed") {
      expect(section.querySelectorAll(".accounts-hub-row")).toHaveLength(2);
      expect(section.querySelector('[data-testid="gateway-routing-off"]')).not.toBeNull();
      expect(section.querySelectorAll("button, input, select")).toHaveLength(0);
    }
    if (section && shown === "unavailable") {
      expect(section.querySelectorAll(".accounts-hub-row")).toHaveLength(2);
      expect(section.querySelectorAll("button, input, select")).toHaveLength(0);
      expect(section.querySelector('[data-testid="gateway-reason"]')).not.toBeNull();
      expect(section.querySelector('[data-testid="gateway-team"]')).not.toBeNull();
      expect(section.closest(".accounts-provider-group")).toBeNull();
    }
    document.body.innerHTML = "";
  }
});

it("shows markup a hub sends where a number belongs as text, not elements", async () => {
  const markup = '<img src=x onerror="alert(1)"><b>bold</b>';
  const hostile = { status: "ready", host: "loopback", inventory: "ok", team_accounts: markup,
    accounts: [{ provider: "claude", label: "hub@example.test", state: "active", recent_requests: markup, recent_failed: markup, recent_minutes: markup }] } as unknown as GatewayInventory;
  setup(true, row, undefined, async () => hostile);
  await settle();
  await new Promise(resolve => setTimeout(resolve, 0));
  const section = document.querySelector<HTMLElement>('[data-testid="accounts-gateway"]')!;
  for (const selector of ['[data-testid="gateway-team"]', ".accounts-cols", ".accounts-num"]) {
    const node = section.querySelector(selector)!;
    expect(node.querySelector("img, b"), selector).toBeNull();
    expect(node.textContent, selector).toContain(markup);
  }
});

it("an unreachable hub shows no capacity number, and a recommended account under 20% left says why on its row", async () => {
  const at = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const low: AccountRow = { ...row, key: "codex:pippenz", provider: "codex", name: "pippenz", login_state: "logged_in", recommendation: "resets Wed 9:12 AM, 14% left", usage_source: "hub", usage_observed_at: at(-5), windows: [{ name: "weekly", used_percent: 86, resets_at: at(2 * 1440) }] };
  setup(true, low, async () => ({ accounts: [low], quota_source: { state: "hub" } }));
  await settle();
  expect(document.querySelector('[data-testid="account-next"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="account-low-pick"]')).not.toBeNull();
  // A window the provider doesn't report stays a visible, named state on the row.
  expect(document.querySelector('[data-testid="account-meter"][data-window="5h"]')?.getAttribute("data-state")).toBe("missing");
  document.body.innerHTML = "";

  const unreachable: AccountRow = { ...low, recommendation: null, usage_source: "hub_unreachable", windows: [], usage_observed_at: null };
  setup(true, unreachable, async () => ({ accounts: [unreachable], quota_source: { state: "unreachable", reason: "dashboard unreachable (ConnectionFailed)" } }));
  await settle();
  expect(document.querySelector('[data-testid="accounts-hub-unreachable"]')).not.toBeNull();
  const meters = [...document.querySelectorAll<HTMLElement>('[data-testid="account-meter"]')];
  expect(meters.map(meter => meter.dataset.state)).toEqual(["unreachable", "unreachable"]);
  expect(meters.some(meter => meter.hasAttribute("data-left"))).toBe(false);
});

it("with the home gateway on, a login it doesn't hold shows no number, and a ↻ check draws the gateway's reading", async () => {
  const at = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const offHub: AccountRow = { ...row, key: "claude:work", name: "work", login_state: "logged_in", usage_source: "not_on_hub", usage_observed_at: null, windows: [] };
  const { host } = setup(false, offHub, async () => ({ accounts: [offHub], quota_source: { state: "hub" } }));
  const check = vi.fn().mockResolvedValue({ checked_at: at(0), observed_at: at(-2), source: "home gateway", reason: null, usage_source: "hub", windows: [{ name: "weekly", used_percent: 30, resets_at: at(2 * 1440) }] });
  Object.assign(host, { checkUsage: check });
  await settle();
  expect(document.querySelector('[data-testid="account-not-on-hub"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="account-meter"][data-left]')).toBeNull();
  document.querySelector<HTMLButtonElement>('[data-testid="account-refresh"]')!.click();
  await vi.waitFor(() => expect(document.querySelector('[data-testid="account-meter"][data-window="week"]')?.getAttribute("data-state")).toBe("live"));
  expect(document.querySelector<HTMLElement>('[data-testid="account-meter"][data-window="week"]')!.dataset.left).toBe("70");
  expect(document.querySelector('[data-testid="account-not-on-hub"]')).toBeNull();

  check.mockResolvedValueOnce({ checked_at: at(0), observed_at: null, source: "home gateway", reason: "Home gateway unreachable (ConnectionFailed)", usage_source: "hub_unreachable", usage_last_read_at: at(-30), windows: [] });
  document.querySelector<HTMLButtonElement>('[data-testid="account-refresh"]')!.click();
  await vi.waitFor(() => expect(document.querySelector('[data-testid="account-hub-unreachable"]')).not.toBeNull());
  expect(document.querySelector('[data-testid="account-hub-unreachable"]')!.textContent).toMatch(/\b30\b/);
  expect(document.querySelector('[data-testid="account-meter"][data-left]')).toBeNull();
});

it("lists Antigravity as one meter per model group and window, or says why it has none", async () => {
  const at = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const unsupported = "Antigravity has one account; named account management is unavailable.";
  const agy: AccountRow = { ...row, key: "antigravity:default", provider: "antigravity", name: "default", display_name: "Antigravity", location: "agy", login_state: "logged_in", is_default: true, usage_observed_at: at(-1),
    capabilities: { remove: unsupported, disable: unsupported, enable: unsupported, rename: unsupported, set_default: unsupported },
    windows: [{ name: "Gemini models 5h", used_percent: 25, resets_at: at(90) }, { name: "Claude and GPT models weekly", used_percent: 10, resets_at: null }, { name: "Claude and GPT models monthly", used_percent: 80, resets_at: at(3 * 1440) }] };
  setup(true, agy);
  await settle();
  const meters = [...document.querySelectorAll<HTMLElement>('[data-testid="account-meter"]')];
  expect(meters.map(meter => meter.querySelector(".meter-window")!.textContent)).toEqual(["Gemini models 5h", "Claude and GPT models weekly", "Claude and GPT models monthly"]);
  expect(meters.map(meter => meter.dataset.left)).toEqual(["75", "90", "20"]);
  expect(document.querySelector('[data-testid="account-actions"]')).toBeNull();
  expect(document.querySelector('[data-testid="account-row"] .provider-avatar[data-harness="agy"] svg.provider-mark')).not.toBeNull();
  document.body.innerHTML = "";

  const signedOut: AccountRow = { ...agy, login_state: "logged_out", windows: [], usage_observed_at: null, reason: "Sign in to Antigravity with a subscription." };
  setup(true, signedOut);
  await settle();
  expect(document.querySelector('[data-testid="antigravity-unavailable"]')!.textContent).toContain("Sign in to Antigravity with a subscription.");
  expect(document.querySelector('[data-testid="account-meter"]')).toBeNull();
  expect(document.querySelector("[data-login]")).toBeNull();
});

it("leads with authoritative hub meters and fused Antigravity headroom, hides local cleanup banners, and drops direct-fallback copy when gateway is on", async () => {
  const at = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const readyHub: GatewayInventory = {
    status: "ready", enabled: true, host: "loopback", inventory: "ok", team_accounts: 0,
    accounts: [
      {
        provider: "claude", label: "hel***@gabber.studio", state: "active", plan: "max",
        recent_requests: 12, recent_failed: 0, recent_minutes: 60, usage_observed_at: at(-2), usage_source: "hub",
        windows: [{ name: "5h", used_percent: 17, resets_at: at(120) }, { name: "weekly", used_percent: 83, resets_at: at(2 * 1440) }],
      },
      {
        provider: "antigravity", label: "agy***@example.test", state: "active",
        recent_requests: 2, recent_failed: 0, usage_observed_at: at(-2), usage_source: "agy_usage",
        windows: [{ name: "Gemini models 5h", used_percent: 25, resets_at: at(90) }],
      },
      { provider: "xai", label: "xai-main", state: "active", recent_requests: 1, recent_failed: 0 },
    ],
  };
  setup(true, row, async () => ({ accounts: [row], gateway_enabled: true }), async () => readyHub);
  await settle();
  await new Promise(resolve => setTimeout(resolve, 0));

  const body = document.querySelector(".accounts-machine-body")!;
  const gw = body.querySelector<HTMLElement>('[data-testid="accounts-gateway"]')!;
  const local = body.querySelector<HTMLElement>('[data-testid="accounts-local-secondary"]')!;
  expect(gw.dataset.gatewayAuthoritative).toBe("true");
  expect(Boolean(gw.compareDocumentPosition(local) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);
  expect(body.querySelector('[data-testid="accounts-cleanup-banner"]')).toBeNull();
  expect(body.querySelector(".needs-cleanup")).toBeNull();
  expect(local.querySelector("[data-login]")).toBeNull();
  expect(gw.querySelector('[data-testid="account-meter"][data-window="5h"]')?.getAttribute("data-left")).toBe("83");
  expect(gw.querySelector('[data-testid="account-meter"][data-window="week"]')?.getAttribute("data-left")).toBe("17");
  expect([...gw.querySelectorAll(".meter-window")].map(el => el.textContent)).toContain("Gemini models 5h");
  expect(gw.querySelector('.provider-avatar[data-harness="grok"] svg.provider-mark')).not.toBeNull();
  document.body.innerHTML = "";

  const downHub: GatewayInventory = {
    status: "unavailable", enabled: true, reason: "hub unreachable (ConnectionFailed)",
    host: "loopback", inventory: "unavailable", inventory_reason: "dashboard unreachable",
    team_accounts: 0, accounts: [], last_read_at: at(-15),
  };
  setup(true, row, async () => ({ accounts: [row], gateway_enabled: true }), async () => downHub);
  await settle();
  await new Promise(resolve => setTimeout(resolve, 0));
  const downSection = document.querySelector<HTMLElement>('[data-testid="accounts-gateway"]')!;
  expect(downSection.dataset.gatewayStatus).toBe("unavailable");
  expect(downSection.dataset.gatewayAuthoritative).toBe("true");
  const reasonNode = document.querySelector('[data-testid="gateway-reason"]')!;
  expect(reasonNode.textContent).toContain(downHub.reason!);
  expect(document.querySelector('[data-testid="accounts-cleanup-banner"]')).toBeNull();
  document.body.innerHTML = "";

  const directHub: GatewayInventory = { status: "off", enabled: false, inventory: "off", team_accounts: 0, accounts: [] };
  setup(true, row, async () => ({ accounts: [row], gateway_enabled: false }), async () => directHub);
  await settle();
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(document.querySelector('[data-testid="accounts-cleanup-banner"]')).not.toBeNull();
  const directGw = document.querySelector('[data-testid="accounts-gateway"]')!;
  const directGroup = document.querySelector(".accounts-provider-group")!;
  expect(Boolean(directGroup.compareDocumentPosition(directGw) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);
});
