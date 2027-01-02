import { commandTokensMarkup } from "./command-tokens";
// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import {
  LaunchSheet, accountLoginCommand, accountStep, defaultAccount, defaultSupervisorCli,
  filterProjects, launchReachable, launchRefusal, launchSheetMarkup, routeStep, sortProjects, supervisorCliLabel,
  type BrowseListing, type GatewayRouteOption, type LaunchHost, type LaunchMachine, type LaunchModel, type LaunchProfiles, type LaunchProject, type LaunchRefusal,
  type LaunchRequest, type LaunchResult, type LaunchTarget, type LaunchTiming, type ProjectCatalog,
} from "./launch-session";
import { canEnableSessionLaunch, launchDropped, launchDroppedNotice, launchGrantCommand, parseGrantedScopes, repairCommand, repairStatus, scopeChoices } from "./pairing-scopes";
import { canLaunch, SessionLaunchGrantError } from "./session-launch-access";
import type { Scope } from "./types";

const CONTROL: Scope[] = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];

function project(name: string, touched: string, running: string | null = null): LaunchProject {
  return { id: `p-${name}`, name, path: `/home/dev/${name}`, last_touched_at: touched, touch_count: 1, running_session: running, target: { kind: "project", id: `p-${name}` } };
}

beforeAll(() => {
  const proto = HTMLDialogElement.prototype as HTMLDialogElement & { showModal: () => void; close: () => void };
  proto.showModal = function (this: HTMLDialogElement) { this.setAttribute("open", ""); };
  proto.close = function (this: HTMLDialogElement) { if (!this.hasAttribute("open")) return; this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
});

afterEach(() => { document.body.innerHTML = ""; vi.useRealTimers(); });

describe("launch model", () => {
  it("sorts projects by recency, then name", () => {
    const sorted = sortProjects([project("b", "2026-09-01T00:00:00Z"), project("a", "2026-09-20T00:00:00Z"), project("c", "2026-09-01T00:00:00Z")]);
    expect(sorted.map((p) => p.name)).toEqual(["a", "b", "c"]);
  });

  it("filters on every word across the name and path", () => {
    const all = [project("cas-src", "2026-09-01T00:00:00Z"), project("gabber-studio", "2026-09-01T00:00:00Z")];
    expect(filterProjects(all, "CAS").map((p) => p.name)).toEqual(["cas-src"]);
    expect(filterProjects(all, "dev studio").map((p) => p.name)).toEqual(["gabber-studio"]);
    expect(filterProjects(all, "  ")).toHaveLength(2);
    expect(filterProjects(all, "nothing")).toEqual([]);
  });

  it("offers only the supervisors the hub launches", () => {
    document.body.innerHTML = launchSheetMarkup();
    expect([...document.querySelectorAll<HTMLInputElement>("input[name=launch-cli]")].map((input) => input.value)).toEqual(["claude", "codex", "grok", "agy", "opencode"]);
  });

  it("defaults the supervisor to the machine's own CLI, else Claude", () => {
    expect(defaultSupervisorCli({ defaultCli: "codex" })).toBe("codex");
    expect(defaultSupervisorCli({ defaultCli: "opencode" })).toBe("opencode");
    expect(defaultSupervisorCli({ defaultCli: "other" })).toBe("claude");
    expect(defaultSupervisorCli(undefined)).toBe("claude");
  });

  it("allows launch only with the session-launch scope", () => {
    expect(canLaunch({ scopes: CONTROL })).toBe(false);
    expect(canLaunch({ scopes: [...CONTROL, "session-launch"] })).toBe(true);
    expect(canLaunch(undefined)).toBe(false);
  });

  it("counts a live or unsteady machine as able to answer, and no other", () => {
    expect([undefined, "Live", "Unsteady"].map((connection) => launchReachable({ connection }))).toEqual([true, true, true]);
    expect(["Reconnecting", "Needs pairing", "Unreachable"].map((connection) => launchReachable({ connection }))).toEqual([false, false, false]);
  });

  it("offers self grant only with all three control scopes", () => {
    expect(canEnableSessionLaunch(CONTROL)).toBe(true);
    for (const scope of ["pane-input", "message-send", "pane-interrupt"] as Scope[]) {
      expect(canEnableSessionLaunch(CONTROL.filter((entry) => entry !== scope))).toBe(false);
    }
  });

  it("seats every refusal on the step that caused it or on the machine, each with a control that is always drawn", () => {
    const seats: Array<[{ status: number; code?: string }, LaunchRefusal["seat"]]> = [
      [{ status: 422, code: "not_logged_in" }, 2],
      [{ status: 400, code: "invalid_profile" }, 2],
      [{ status: 422, code: "cli_missing" }, 2],
      [{ status: 422, code: "profile_missing" }, 2],
      [{ status: 422, code: "cli_probe_failed" }, 2],
      [{ status: 400, code: "invalid_supervisor_cli" }, 2],
      [{ status: 422, code: "gateway_unavailable" }, 2],
      [{ status: 400, code: "invalid_routing" }, 2],
      [{ status: 400, code: "invalid_workers" }, 3],
      [{ status: 400, code: "invalid_target" }, 1],
      [{ status: 500, code: "containment_unavailable" }, "machine"],
      [{ status: 409, code: "name_in_use" }, "machine"],
      [{ status: 401, code: "revoked" }, "machine"],
      [{ status: 401, code: "scope_denied" }, "machine"],
      [{ status: 200, code: "not_listed" }, "machine"],
      [{ status: 200, code: "ended" }, "machine"],
      [{ status: 0, code: "route_unknown" }, "machine"],
      [{ status: 500, code: "a_code_from_a_newer_hub" }, "machine"],
      [{ status: 0 }, "machine"],
      [{ status: 404 }, "machine"],
      [{ status: 405 }, "machine"],
      [{ status: 500 }, "machine"],
    ];
    for (const [result, seat] of seats) {
      const refusal = launchRefusal(result, { cli: "claude", machine: "Atlas", profile: "main", project: "cas-src" });
      expect(refusal.seat, JSON.stringify(result)).toBe(seat);
      expect(refusal.actions.some((action) => action !== "use-account"), JSON.stringify(result)).toBe(true);
    }
  });
});

describe("session launch scope (cas-0f51)", () => {
  it("keeps an invitation that grants session:launch instead of downgrading it to read-only", () => {
    expect(parseGrantedScopes("machine:read,session:launch")).toEqual(["machine-read", "session-launch"]);
  });

  it("offers the launch box only when the invitation grants it", () => {
    expect(scopeChoices(CONTROL, CONTROL).map((c) => c.scope)).not.toContain("session-launch");
    expect(scopeChoices(undefined, CONTROL).map((c) => c.scope)).not.toContain("session-launch");
    const granted = [...CONTROL, "session-launch"] as Scope[];
    expect(scopeChoices(granted, granted).find((c) => c.scope === "session-launch")).toMatchObject({ granted: true, checked: true });
  });


  it("re-pairs with the current scopes plus launch", () => {
    expect(launchGrantCommand("https://hub.example", CONTROL)).toBe("cas hub pair --origin https://hub.example --scopes machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt,session:launch");
    expect(launchGrantCommand("https://hub.example", ["machine-read", "session-launch"])).toBe("cas hub pair --origin https://hub.example --scopes machine:read,session:launch");
  });
});

type Calls = {
  launches: Array<{ machineId: string; request: LaunchRequest }>;
  timings: Array<{ machineId: string; timing: LaunchTiming }>;
  grants: string[];
  opened: Array<[string, string]>;
  browsed: Array<[string, string]>;
  projects: string[];
  accounts: string[];
  pairing: string[];
};

function sheet(options: {
  machines: LaunchMachine[];
  current?: string;
  catalog?: ProjectCatalog;
  listing?: (root: string, path: string) => BrowseListing;
  result?: LaunchResult | Promise<LaunchResult>;
  listedAfter?: number;
  profiles?: LaunchProfiles | ((target?: LaunchTarget, machineId?: string, profile?: string) => Promise<LaunchProfiles>);
  grantError?: SessionLaunchGrantError;
  grantWait?: Promise<void>;
  ended?: string;
}): { sheet: LaunchSheet; calls: Calls; dialog: () => HTMLDialogElement } {
  const calls: Calls = { launches: [], timings: [], grants: [], opened: [], browsed: [], projects: [], accounts: [], pairing: [] };
  let polls = 0;
  const host: LaunchHost = {
    machines: () => options.machines,
    currentMachineId: () => options.current ?? options.machines[0]?.id,
    projects: async (machineId) => { calls.projects.push(machineId); return options.catalog ?? { projects: [], browse_roots: [] }; },
    profiles: async (machineId, _signal, target, profile) => typeof options.profiles === "function" ? options.profiles(target, machineId, profile) : options.profiles ?? {},
    browse: async (_machine, root, path) => { calls.browsed.push([root, path]); return options.listing!(root, path); },
    launch: async (machineId, request) => { calls.launches.push({ machineId, request }); return options.result ?? { ok: true, session: "new-otter-1", attached: false }; },
    reportLaunchTiming: (machineId, timing) => { calls.timings.push({ machineId, timing }); },
    grant: async (machineId) => { calls.grants.push(machineId); await options.grantWait; if (options.grantError) throw options.grantError; const machine = options.machines.find((entry) => entry.id === machineId); if (machine) machine.scopes = [...machine.scopes, "session-launch"]; },
    sessionListed: async () => options.ended ? { ended: options.ended } : ++polls >= (options.listedAfter ?? 1),
    open: (machineId, session) => { calls.opened.push([machineId, session]); },
    openAccounts: (machineId) => { calls.accounts.push(machineId); },
    openPairing: (machineId) => { calls.pairing.push(machineId); },
  };
  const instance = new LaunchSheet(host, document);
  return { sheet: instance, calls, dialog: () => document.querySelector<HTMLDialogElement>("#launch-dialog")! };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
const q = <T extends HTMLElement = HTMLElement>(root: ParentNode, selector: string): T => root.querySelector<T>(selector)!;
const pick = (dialog: HTMLDialogElement, selector: string) => {
  const input = q<HTMLInputElement>(dialog, selector);
  input.checked = true;
  input.dispatchEvent(new Event("change", { bubbles: true }));
};
const submit = (dialog: HTMLDialogElement) => { q(dialog, "form").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); };
const machineState = (dialog: HTMLDialogElement) => q(dialog, '[data-testid="launch-machine"]').dataset.state;
const rail = (dialog: HTMLDialogElement) => [...dialog.querySelectorAll<HTMLElement>('[data-testid="launch-rail"] li')];
const shownSteps = (dialog: HTMLDialogElement) => [...dialog.querySelectorAll<HTMLElement>("[data-launch-step]")].filter((group) => !group.hidden).map((group) => group.dataset.launchStep);
const foot = (dialog: HTMLDialogElement, action: string) => q<HTMLButtonElement>(dialog, `.launch-foot [data-launch-action="${action}"]`);
const account = (dialog: HTMLDialogElement, name: string) => q<HTMLInputElement>(dialog, `input[name="launch-account"][value="${name}"]`);

const ATLAS: LaunchMachine = { id: "atlas", label: "Atlas", scopes: [...CONTROL, "session-launch"] };
const CATALOG: ProjectCatalog = { projects: [project("cas-src", "2026-09-27T00:00:00Z")], browse_roots: [] };
const CAS_SRC: LaunchTarget = { kind: "project", id: "p-cas-src" };
const ACCOUNTS: LaunchProfiles = {
  claude: { installed: true, profiles: [
    { name: "main", logged_in: true, is_default: true },
    { name: "support@petrastella.io", logged_in: true, is_default: false },
    { name: "old@petrastella.io", logged_in: false, is_default: false },
  ] },
  codex: { installed: true, profiles: [], error: "cli_probe_failed" },
  grok: { installed: true, profiles: [] },
  agy: { installed: true, profiles: [] },
};

describe("LaunchSheet", () => {
  it("starts with the defaults in two presses, a project then Start, and lands once the session is listed", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, listedAfter: 2 });
    s.open();
    await flush();
    expect(shownSteps(dialog())).toEqual(["1"]);
    expect(foot(dialog(), "start").disabled).toBe(true);
    pick(dialog(), 'input[name="launch-project"]');
    expect(foot(dialog(), "start").disabled).toBe(false);
    submit(dialog());
    await vi.waitFor(() => expect(calls.opened).toEqual([["atlas", "new-otter-1"]]), { timeout: 3000 });
    expect(calls.launches).toEqual([{ machineId: "atlas", request: { target: CAS_SRC, supervisor_cli: "claude" } }]);
    expect(calls.launches[0]!.request).not.toHaveProperty("workers");
    expect(dialog().open).toBe(false);
    expect(calls.timings).toHaveLength(1);
    const { machineId, timing } = calls.timings[0]!;
    expect([machineId, timing.session, Object.keys(timing).sort()]).toEqual(["atlas", "new-otter-1", ["click_to_accepted_ms", "click_to_close_ms", "session"]]);
    expect(timing.click_to_accepted_ms).toBeLessThan(500);
    expect(timing.click_to_close_ms).toBeGreaterThanOrEqual(900);
  });

  it("lands straight away when the machine joins an already-running session", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, result: { ok: true, session: "patient-pelican-9", attached: true } });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    submit(dialog());
    await vi.waitFor(() => expect(calls.opened).toEqual([["atlas", "patient-pelican-9"]]));
    expect(calls.timings, "joining a running session starts no launch to time").toEqual([]);
  });

  it("asks for a project before Next leaves step 1, then walks the steps without starting anything", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG });
    s.open();
    await flush();
    const list = q(dialog(), '[data-launch-list="known"]');
    foot(dialog(), "next").click();
    expect(shownSteps(dialog())).toEqual(["1"]);
    expect(rail(dialog())[0]!.hasAttribute("data-warn")).toBe(true);
    expect(list.getAttribute("aria-invalid")).toBe("true");
    expect(dialog().querySelector(`#${list.getAttribute("aria-describedby")}`)?.getAttribute("role")).toBe("alert");
    pick(dialog(), 'input[name="launch-project"]');
    expect(rail(dialog())[0]!.hasAttribute("data-warn")).toBe(false);
    expect(list.getAttribute("aria-invalid")).toBe("false");
    expect(list.hasAttribute("aria-describedby")).toBe(false);
    foot(dialog(), "next").click();
    expect(shownSteps(dialog())).toEqual(["2"]);
    expect(rail(dialog()).map((item) => item.dataset.state)).toEqual(["done", "current", "todo"]);
    expect(rail(dialog())[1]!.getAttribute("aria-current")).toBe("step");
    foot(dialog(), "next").click();
    expect(shownSteps(dialog())).toEqual(["3"]);
    expect(foot(dialog(), "next").hidden).toBe(true);
    foot(dialog(), "back").click();
    expect(shownSteps(dialog())).toEqual(["2"]);
    expect(calls.launches).toEqual([]);
  });

  it("lists startable projects by recency, opens a running one instead of starting it, and offers folders only with a root", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: { projects: [project("old", "2026-01-01T00:00:00Z"), project("mid", "2026-06-01T00:00:00Z"), project("cas-src", "2026-09-27T00:00:00Z", "patient-pelican-9")], browse_roots: [] } });
    s.open();
    await flush();
    expect([...dialog().querySelectorAll<HTMLInputElement>('input[name="launch-project"]')].map((input) => input.value)).toEqual(["p-mid", "p-old"]);
    expect(dialog().querySelector('[data-launch-action="browse"]')).toBeNull();
    q(dialog(), "[data-launch-attach]").click();
    expect(calls.opened).toEqual([["atlas", "patient-pelican-9"]]);
    expect(calls.launches).toEqual([]);
    expect(dialog().open).toBe(false);
  });

  it("browses the launch roots without dropping the chosen project: folders open, only repositories can be chosen (TAB-10)", async () => {
    const root = { id: "root-1", name: "code", path: "/home/dev/code" };
    const { sheet: s, calls, dialog } = sheet({
      machines: [ATLAS],
      catalog: { projects: CATALOG.projects, browse_roots: [root, { id: "root-2", name: "work", path: "/home/dev/work" }] },
      listing: (_root, path) => path === ""
        ? { root, path: "", truncated: false, entries: [{ name: "clients", path: "clients", launchable: false, project_id: null, target: null }] }
        : { root, path, truncated: true, entries: [{ name: "acme", path: "clients/acme", launchable: true, project_id: null, target: { kind: "browse", root_id: "root-1", path: "clients/acme" } }] },
    });
    s.open();
    await flush();
    const known = () => q<HTMLInputElement>(dialog(), 'input[name="launch-project"]');
    pick(dialog(), 'input[name="launch-project"]');
    q(dialog(), '[data-launch-action="browse"]').click();
    expect(q(dialog(), "[data-launch-known]").hidden).toBe(true);
    expect(calls.browsed).toEqual([]);
    q(dialog(), '[data-launch-root="root-1"][data-launch-folder=""]').click();
    await flush();
    expect(calls.browsed).toEqual([["root-1", ""]]);
    expect(dialog().querySelectorAll('input[name="launch-folder"]')).toHaveLength(0);
    q(dialog(), '[data-launch-folder="clients"]').click();
    await flush();
    expect(calls.browsed.at(-1)).toEqual(["root-1", "clients"]);
    expect(q(dialog(), '.launch-crumbs [aria-current="location"]').textContent).toBe("clients");
    q(dialog(), '[data-launch-action="known"]').click();
    expect(q(dialog(), "[data-launch-known]").hidden).toBe(false);
    expect(known().checked).toBe(true);
    expect(foot(dialog(), "start").disabled).toBe(false);
    q(dialog(), '[data-launch-action="browse"]').click();
    pick(dialog(), 'input[name="launch-folder"]');
    expect(known().checked).toBe(false);
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request.target).toEqual({ kind: "browse", root_id: "root-1", path: "clients/acme" }));
  });

  it("bounds the worker count at 0 and 16", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    const fewer = q(dialog(), '[data-launch-action="fewer"]');
    const more = q(dialog(), '[data-launch-action="more"]');
    const count = q(dialog(), "[data-launch-workers]");
    expect(fewer.getAttribute("aria-disabled")).toBe("true");
    fewer.click();
    expect(count.textContent).toBe("0");
    for (let press = 0; press < 20; press += 1) more.click();
    expect(more.getAttribute("aria-disabled")).toBe("true");
    expect(fewer.getAttribute("aria-disabled")).toBe("false");
    expect(count.textContent).toBe("16");
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request.workers).toBe(16));
  });

  it("shows the plan as sent while starting, and a sheet closed meanwhile never lands", async () => {
    let release!: (result: LaunchResult) => void;
    const result = new Promise<LaunchResult>((resolve) => { release = resolve; });
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, result });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    submit(dialog());
    expect(q(dialog(), '[data-testid="launch-recap"]').hidden).toBe(false);
    expect(dialog().querySelectorAll('[data-testid="launch-recap"] dt')).toHaveLength(3);
    expect(q(dialog(), ".launch-steps").hidden).toBe(true);
    expect(rail(dialog()).map((item) => item.dataset.state)).toEqual(["done", "done", "done"]);
    expect(["close", "back", "next", "start"].map((action) => foot(dialog(), action).hidden)).toEqual([false, true, true, true]);
    foot(dialog(), "close").click();
    expect(dialog().open).toBe(false);
    release({ ok: true, session: "new-otter-1", attached: true });
    await flush();
    expect(calls.opened).toEqual([]);
  });

  it("reopens on the machine's defaults, not the last visit's choices (QA F01)", async () => {
    const { sheet: s, dialog } = sheet({ machines: [ATLAS], profiles: ACCOUNTS, catalog: CATALOG });
    s.open();
    await flush();
    const search = q<HTMLInputElement>(dialog(), 'input[name="launch-query"]');
    search.value = "cas";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    pick(dialog(), 'input[name="launch-project"]');
    pick(dialog(), 'input[name="launch-cli"][value="codex"]');
    q(dialog(), '[data-launch-action="more"]').click();
    q(dialog(), '[data-launch-action="more"]').click();
    foot(dialog(), "next").click();
    expect(shownSteps(dialog())).toEqual(["2"]);
    s.close();
    s.open();
    await flush();
    expect(shownSteps(dialog())).toEqual(["1"]);
    expect(search.value).toBe("");
    expect(dialog().querySelector('input[name="launch-project"]:checked')).toBeNull();
    expect(foot(dialog(), "start").disabled).toBe(true);
    expect(q<HTMLInputElement>(dialog(), 'input[name="launch-cli"][value="claude"]').checked).toBe(true);
    expect(account(dialog(), "main").checked).toBe(true);
    expect(q(dialog(), "[data-launch-workers]").textContent).toBe("0");
  });
});

describe("the machine line", () => {
  it("asks before a first start, changes nothing until Allow, then loads the machine's projects", async () => {
    const machine: LaunchMachine = { id: "atlas", label: "Atlas", scopes: [...CONTROL] };
    const { sheet: s, calls, dialog } = sheet({ machines: [machine] });
    s.open();
    await flush();
    expect(machineState(dialog())).toBe("grant");
    expect(q<HTMLFieldSetElement>(dialog(), ".launch-steps").disabled).toBe(true);
    expect(calls.projects).toEqual([]);
    foot(dialog(), "close").click();
    expect(machine.scopes).toEqual(CONTROL);
    s.open();
    await flush();
    expect(machineState(dialog())).toBe("grant");
    expect(calls.grants).toEqual([]);
    q(dialog(), '[data-launch-action="allow"]').click();
    await vi.waitFor(() => expect(machineState(dialog())).toBe("ok"));
    expect(calls.grants).toEqual(["atlas"]);
    expect(calls.projects).toEqual(["atlas"]);
    expect(calls.launches).toEqual([]);
    expect(q<HTMLFieldSetElement>(dialog(), ".launch-steps").disabled).toBe(false);
    await vi.waitFor(() => expect(document.activeElement).toBe(q(dialog(), 'input[name="launch-query"]')));
  });

  it("asks for the permission again when a start is refused as not allowed, and one Allow sends one grant", async () => {
    let release!: () => void;
    const grantWait = new Promise<void>((resolve) => { release = resolve; });
    const { sheet: s, calls, dialog } = sheet({ machines: [{ ...ATLAS }], catalog: CATALOG, result: { ok: false, status: 403, code: "scope_denied" }, grantWait });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    submit(dialog());
    await vi.waitFor(() => expect(machineState(dialog())).toBe("grant"));
    expect(q<HTMLFieldSetElement>(dialog(), ".launch-steps").disabled).toBe(true);
    expect(foot(dialog(), "start").disabled).toBe(true);
    const allow = () => q(dialog(), '[data-launch-action="allow"]');
    allow().click();
    expect(allow().getAttribute("aria-disabled")).toBe("true");
    allow().click();
    expect(calls.grants).toEqual(["atlas"]);
    release();
    await vi.waitFor(() => expect(machineState(dialog())).toBe("ok"));
    expect(calls.grants).toEqual(["atlas"]);
    expect(calls.launches).toHaveLength(1);
  });

  it("offers a read-only pairing a new pairing only: no Allow and no command", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [{ id: "atlas", label: "Atlas", scopes: ["machine-read", "session-read", "pane-read"] }] });
    s.open();
    await flush();
    expect(machineState(dialog())).toBe("invite");
    expect(dialog().querySelector('[data-launch-action="allow"]')).toBeNull();
    expect(dialog().querySelector("code")).toBeNull();
    q(dialog(), '[data-launch-action="pair-again"]').click();
    expect(calls.pairing).toEqual(["atlas"]);
    expect(calls.grants).toEqual([]);
  });

  it("turns to pairing again when the machine refuses the grant, and asks afresh on reopen", async () => {
    const { sheet: s, dialog } = sheet({ machines: [{ id: "atlas", label: "Atlas", scopes: CONTROL }], grantError: new SessionLaunchGrantError(403, "Pair with a control invitation.") });
    s.open();
    await flush();
    q(dialog(), '[data-launch-action="allow"]').click();
    await vi.waitFor(() => expect(machineState(dialog())).toBe("invite"));
    expect(dialog().querySelector('[data-launch-action="allow"]')).toBeNull();
    expect(dialog().querySelector("code")).toBeNull();
    await vi.waitFor(() => expect(document.activeElement).toBe(q(dialog(), '[data-launch-action="pair-again"]')));
    s.close();
    s.open();
    await flush();
    expect(machineState(dialog())).toBe("grant");
  });

  it("opens on a machine that can start one now, else the one asked for, and grants only the machine chosen", async () => {
    const machines: LaunchMachine[] = [
      { id: "atlas", label: "Atlas", scopes: [...CONTROL, "session-launch"], connection: "Reconnecting" },
      { id: "studio", label: "Studio", scopes: [...CONTROL] },
      { id: "forge", label: "Forge", scopes: [...CONTROL, "session-launch"], connection: "Live" },
    ];
    const { sheet: s, calls, dialog } = sheet({ machines, current: "atlas" });
    s.open();
    await flush();
    expect(calls.projects).toEqual(["forge"]);
    const change = () => q(dialog(), '[data-launch-action="change"]');
    change().click();
    expect(change().getAttribute("aria-expanded")).toBe("true");
    expect(q(dialog(), '[data-launch-machine][aria-current="true"]').dataset.launchMachine).toBe("forge");
    q(dialog(), '[data-launch-machine="studio"]').click();
    expect(machineState(dialog())).toBe("grant");
    q(dialog(), '[data-launch-action="allow"]').click();
    await vi.waitFor(() => expect(machineState(dialog())).toBe("ok"));
    expect(calls.grants).toEqual(["studio"]);
    expect(calls.projects).toEqual(["forge", "studio"]);
    s.close();
    s.open("atlas");
    await flush();
    expect(machineState(dialog())).toBe("offline");
    expect(calls.projects).toEqual(["forge", "studio"]);
  });

  it("asks nothing of a machine that can't answer, and loads its projects once it is back (cas-0e14 F30)", async () => {
    const machines: LaunchMachine[] = [{ ...ATLAS, connection: "Needs pairing" }];
    const { sheet: s, calls, dialog } = sheet({ machines, catalog: CATALOG, profiles: ACCOUNTS });
    s.open();
    await flush();
    const steps = q<HTMLFieldSetElement>(dialog(), ".launch-steps");
    const projects = () => dialog().querySelectorAll('input[name="launch-project"]');
    expect(machineState(dialog())).toBe("offline");
    expect(dialog().querySelector('[data-launch-action="pair-again"]')).not.toBeNull();
    expect(dialog().querySelector("[data-announcer]")).not.toBeNull();
    expect(document.body.querySelector(":scope > [data-announcer]")).toBeNull();
    expect(steps.disabled).toBe(true);
    expect([foot(dialog(), "next").disabled, foot(dialog(), "start").disabled]).toEqual([true, true]);
    expect(q(dialog(), "[data-launch-accounts]").dataset.state).toBe("hidden");
    expect(calls.projects).toEqual([]);
    machines[0] = { ...ATLAS, connection: "Live" };
    s.refresh();
    await flush();
    expect(calls.projects).toEqual(["atlas"]);
    expect(machineState(dialog())).toBe("ok");
    expect(steps.disabled).toBe(false);
    expect(projects()).toHaveLength(1);
    machines[0] = { ...ATLAS, connection: "Reconnecting" };
    s.refresh();
    expect(machineState(dialog())).toBe("offline");
    expect(dialog().querySelector('[data-launch-action="pair-again"]')).toBeNull();
    expect(steps.disabled).toBe(true);
    expect(projects()).toHaveLength(0);
  });

  it("carries a machine's refusal with its controls, the machine's own words closed until asked for", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, result: { ok: false, status: 500, code: "containment_unavailable", detail: "user manager is not running" } });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    submit(dialog());
    await vi.waitFor(() => expect(machineState(dialog())).toBe("refused"));
    const line = q(dialog(), '[data-testid="launch-machine"]');
    expect(shownSteps(dialog())).toEqual(["1"]);
    expect(q(dialog(), ".launch-steps").hidden).toBe(false);
    expect(q<HTMLDetailsElement>(line, "details").open).toBe(false);
    expect(dialog().querySelector("code")).toBeNull();
    q(line, '[data-launch-action="check-machine"]').click();
    expect(calls.pairing).toEqual(["atlas"]);
    q(line, '[data-launch-action="try-again"]').click();
    await vi.waitFor(() => expect(calls.launches).toHaveLength(2));
  });
});

describe("accounts (cas-9666)", () => {
  it("preselects the logged-in default, else the first logged-in account", () => {
    expect(defaultAccount(ACCOUNTS.claude)).toBe("main");
    expect(defaultAccount({ installed: true, profiles: [{ name: "a", logged_in: false, is_default: true }, { name: "b", logged_in: true, is_default: false }] })).toBe("b");
    expect(defaultAccount({ installed: true, profiles: [{ name: "a", logged_in: false, is_default: true }] })).toBeUndefined();
  });

  it("names the login command, quoting anything unusual", () => {
    expect(accountLoginCommand("claude", "support@petrastella.io")).toBe("cas claude login support@petrastella.io");
    expect(accountLoginCommand("codex", "my team")).toBe("cas codex login 'my team'");
  });

  it("hides the step for Grok and a missing CLI, and falls back to the default when a check fails, offering Sign in only for a signed-out default", () => {
    const ready = { status: "ready", data: { ...ACCOUNTS, codex: { installed: false, profiles: [] } } };
    expect(accountStep("grok", ready, "Atlas").kind).toBe("hidden");
    expect(accountStep("codex", ready, "Atlas").kind).toBe("hidden");
    expect(accountStep("claude", ready, "Atlas").kind).toBe("list");
    expect(accountStep("codex", { status: "ready", data: ACCOUNTS }, "Atlas")).toMatchObject({ kind: "unavailable", signIn: false });
    expect(accountStep("claude", { status: "ready", data: { claude: { installed: true, profiles: [], error: "not_logged_in" } } }, "Atlas")).toMatchObject({ kind: "unavailable", signIn: true });
    expect(accountStep("claude", { status: "failed" }, "Atlas")).toMatchObject({ kind: "unavailable", signIn: false });
    expect(accountStep("claude", { status: "loading" }, "Atlas").kind).toBe("loading");
  });

  it("starts on a hand-picked account, keeps it along the supervisor strip and back, and never offers a signed-out one", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], profiles: ACCOUNTS, catalog: CATALOG });
    s.open();
    await flush();
    expect(q(dialog(), "[data-launch-accounts]").dataset.state).toBe("list");
    expect(account(dialog(), "main").checked).toBe(true);
    const out = q(dialog(), 'div[data-account="old@petrastella.io"]');
    expect(out.querySelector("input")).toBeNull();
    expect(dialog().querySelector("code")).toBeNull();
    q(out, '[data-launch-action="sign-in"]').click();
    expect(calls.accounts).toEqual(["atlas"]);
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    pick(dialog(), 'input[name="launch-account"][value="support@petrastella.io"]');
    pick(dialog(), 'input[name="launch-cli"][value="codex"]');
    pick(dialog(), 'input[name="launch-cli"][value="claude"]');
    expect(account(dialog(), "support@petrastella.io").checked).toBe(true);
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: CAS_SRC, supervisor_cli: "claude", profile: "support@petrastella.io" }));
  });

  it("has no accounts for Grok, offers a retry when Codex's check failed, and sends no account for either", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], profiles: ACCOUNTS, catalog: CATALOG });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    const accounts = q(dialog(), "[data-launch-accounts]");
    pick(dialog(), 'input[name="launch-cli"][value="codex"]');
    expect(accounts.dataset.state).toBe("unavailable");
    expect(accounts.querySelector('[data-launch-action="retry-accounts"]')).not.toBeNull();
    expect(rail(dialog())[1]!.hasAttribute("data-warn")).toBe(true);
    pick(dialog(), 'input[name="launch-cli"][value="grok"]');
    expect(accounts.dataset.state).toBe("hidden");
    expect(rail(dialog())[1]!.hasAttribute("data-warn")).toBe(false);
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: CAS_SRC, supervisor_cli: "grok" }));
  });

  it("offers Antigravity only on a machine that has it, with no account step, and launches it as agy", async () => {
    const strip = (dialog: HTMLDialogElement) => q<HTMLInputElement>(dialog, 'input[name="launch-cli"][value="agy"]').parentElement!;
    const missing = sheet({ machines: [ATLAS], profiles: { ...ACCOUNTS, agy: { installed: false, profiles: [] } }, catalog: CATALOG });
    missing.sheet.open();
    await flush();
    expect(strip(missing.dialog()).hidden).toBe(true);
    document.body.innerHTML = "";
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], profiles: ACCOUNTS, catalog: CATALOG });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    expect(strip(dialog()).hidden).toBe(false);
    pick(dialog(), 'input[name="launch-cli"][value="agy"]');
    expect(q(dialog(), "[data-launch-accounts]").dataset.state).toBe("hidden");
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: CAS_SRC, supervisor_cli: "agy" }));
  });

  it("starts OpenCode only on a model picked here, and says what to run while its server is down", async () => {
    const down = "the local model server did not answer. Run `oc-qwen4` in a terminal of your own";
    let models: LaunchModel[] = [{ id: "local-qwen4/qwen4-35b", checked: true, reason: down }, { id: "deepseek/flash", checked: false, reason: "Not checked with Cassy yet" }];
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, profiles: () => Promise.resolve({ ...ACCOUNTS, opencode: { installed: true, profiles: [], models } }) });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    pick(dialog(), 'input[name="launch-cli"][value="opencode"]');
    const step = () => q(dialog(), "[data-launch-accounts]");
    expect(step().textContent).toContain("deepseek/flash");
    expect(step().querySelector("code")?.textContent).toBe("oc-qwen4");
    expect(step().querySelector("input")).toBeNull();
    submit(dialog());
    await flush();
    expect(q(dialog(), '[data-launch-note="2"]').textContent).toContain("No OpenCode model can start on Atlas");
    models = [{ id: "lmstudio/mlx/fresh:7b", checked: true, local: true }];
    step().querySelector<HTMLButtonElement>('[data-launch-action="retry-accounts"]')!.click();
    await flush();
    submit(dialog());
    await flush();
    expect(q(dialog(), '[data-launch-note="2"]').textContent).toContain("Choose a model");
    expect((document.activeElement as HTMLInputElement).name).toBe("launch-model");
    expect(step().textContent).toContain("Loaded on Atlas");
    expect(calls.launches).toEqual([]);
    pick(dialog(), 'input[name="launch-model"]');
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: CAS_SRC, supervisor_cli: "opencode", model: "lmstudio/mlx/fresh:7b" }));

    document.body.innerHTML = "";
    let late!: (profiles: LaunchProfiles) => void;
    const requests: string[] = [];
    const work = { name: "work", is_default: false, logged_in: false };
    const routed = sheet({ machines: [ATLAS], catalog: CATALOG, result: { ok: false, status: 422, code: "model_unavailable" }, profiles: async (target, _, profile) => {
      if (requests.length || profile) requests.push(profile ?? "main");
      if (!profile) return {
        ...ACCOUNTS,
        gateway: { available: true, preselected: "gateway", clients: ["codex"], supervisor_clients: ["codex"] },
        opencode: { installed: true, profiles: [
          { name: "main", is_default: true, logged_in: false, models: [...models, { id: "local/home", checked: true, local: true }] },
          { ...work },
        ] },
      };
      if (requests.length === 1) return new Promise<LaunchProfiles>((resolve) => { late = resolve; });
      if (requests.length === 2) throw new Error("probe failed");
      return { opencode: { installed: true, profiles: [{ name: "main", is_default: true, logged_in: false }, { ...work, models: target ? models : [] }] } };
    } });
    routed.sheet.open();
    await flush();
    pick(routed.dialog(), 'input[name="launch-project"]');
    await flush();
    pick(routed.dialog(), 'input[name="launch-cli"][value="opencode"]');
    pick(routed.dialog(), 'input[name="launch-model"]');
    pick(routed.dialog(), 'input[name="launch-account"][value="work"]');
    expect(routed.dialog().textContent).toContain("Finding OpenCode");
    pick(routed.dialog(), 'input[name="launch-account"][value="main"]');
    pick(routed.dialog(), 'input[name="launch-account"][value="work"]');
    await flush();
    expect(routed.dialog().textContent).toContain("couldn't list");
    q(routed.dialog(), '[data-launch-action="retry-accounts"]').click();
    await flush();
    late({ opencode: { installed: true, profiles: [{ ...work, models: [] }] } });
    await flush();
    expect(requests).toEqual(["work", "work", "work"]);
    expect(routed.dialog().textContent).not.toContain("local/home");
    expect(routed.dialog().querySelector("input[name=launch-model]:checked")).toBeNull();
    submit(routed.dialog());
    await flush();
    expect(routed.calls.launches).toEqual([]);
    pick(routed.dialog(), 'input[name="launch-model"]');
    submit(routed.dialog());
    await vi.waitFor(() => expect(routed.calls.launches[0]?.request).toEqual({
      target: CAS_SRC, supervisor_cli: "opencode", profile: "work", model: "lmstudio/mlx/fresh:7b", routing: "gateway",
    }));
    await flush();
    expect(requests.slice(3)).toEqual(["work"]);
    expect(routed.dialog().querySelector("input[name=launch-model]:checked")).toBeNull();
    pick(routed.dialog(), 'input[name="launch-account"][value="main"]');
    expect(routed.dialog().textContent).toContain("local/home");
  });

  it("keeps main's models when a refresh finds the last named OpenCode profile gone", async () => {
    const model: LaunchModel = { id: "local/home", checked: true, local: true };
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], catalog: CATALOG, profiles: async (_target, _machine, profile) => {
      if (profile === "work") throw Object.assign(new Error("gone"), { code: "invalid_profile" });
      if (profile) return { opencode: { installed: true, profiles: [], models: [model] } };
      return { ...ACCOUNTS, opencode: { installed: true, profiles: [
        { name: "main", is_default: true, logged_in: false, detail: "OpenCode did not answer." }, { name: "work", is_default: false, logged_in: false },
      ] } };
    } });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    pick(dialog(), 'input[name="launch-cli"][value="opencode"]');
    pick(dialog(), 'input[name="launch-account"][value="work"]');
    await flush();
    expect(q<HTMLInputElement>(dialog(), 'input[name="launch-account"]:checked').value).toBe("main");
    expect(dialog().textContent).toContain("OpenCode did not answer.");
    q(dialog(), '[data-launch-action="retry-accounts"]').click();
    await flush();
    expect(dialog().querySelector('input[name="launch-account"]')).toBeNull();
    pick(dialog(), 'input[name="launch-model"]');
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: CAS_SRC, supervisor_cli: "opencode", model: "local/home" }));
  });

  it("moves a supervisor the next machine doesn't have to one it does, says so, and gives the choice back where it can run", async () => {
    let answer!: (profiles: LaunchProfiles) => void;
    const { sheet: s, calls, dialog } = sheet({
      machines: [ATLAS, { ...ATLAS, id: "borealis", label: "Borealis" }],
      catalog: CATALOG,
      profiles: (_target, machineId) => machineId === "atlas" ? Promise.resolve(ACCOUNTS) : new Promise((resolve) => { answer = resolve; }),
    });
    const change = (id: string) => { q(dialog(), '[data-launch-action="change"]').click(); q(dialog(), `[data-launch-machine="${id}"]`).click(); };
    const checked = () => q<HTMLInputElement>(dialog(), 'input[name="launch-cli"]:checked').value;
    const offered = () => [...dialog().querySelectorAll<HTMLInputElement>('input[name="launch-cli"]')].filter((input) => !input.parentElement!.hidden).map((input) => input.value);
    const told = () => dialog().querySelector('[data-testid="launch-moved"]')?.textContent;
    s.open();
    await flush();
    for (const cli of ["agy", "grok"] as const) {
      pick(dialog(), `input[name="launch-cli"][value="${cli}"]`);
      change("borealis");
      await flush();
      pick(dialog(), 'input[name="launch-project"]');
      submit(dialog());
      expect([checked(), told()]).toEqual([cli, undefined]);
      answer({ ...ACCOUNTS, [cli]: { installed: false, profiles: [] } });
      await flush();
      expect(checked()).toBe("claude");
      expect(offered()).not.toContain(cli);
      expect(told()).toMatch(new RegExp(`Borealis.*${supervisorCliLabel(cli)}.*Claude`));
      expect(calls.launches).toEqual([]);
      change("atlas");
      await flush();
      expect([checked(), told()]).toEqual([cli, undefined]);
    }
  });

  it("refreshes the chosen project's recommendation and ignores an older project's late answer", async () => {
    const recommended = structuredClone(ACCOUNTS);
    recommended.claude!.profiles[1]!.recommendation = "Project threshold leaves 41% headroom";
    let release!: (profiles: LaunchProfiles) => void;
    const pending = new Promise<LaunchProfiles>((resolve) => { release = resolve; });
    const requests: Array<LaunchTarget | undefined> = [];
    const { sheet: s, calls, dialog } = sheet({
      machines: [ATLAS],
      catalog: { projects: [project("first", "2026-09-27"), project("second", "2026-09-28")], browse_roots: [] },
      profiles: async (target) => {
        requests.push(target);
        if (target?.kind === "project" && target.id === "p-first") return pending;
        return target ? recommended : ACCOUNTS;
      },
    });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"][value="p-first"]');
    expect(q(dialog(), "[data-launch-accounts]").dataset.state).toBe("loading");
    pick(dialog(), 'input[name="launch-project"][value="p-second"]');
    await flush();
    expect(requests).toEqual([undefined, { kind: "project", id: "p-first" }, { kind: "project", id: "p-second" }]);
    expect(account(dialog(), "support@petrastella.io").checked).toBe(true);
    release(ACCOUNTS);
    await flush();
    expect(account(dialog(), "support@petrastella.io").checked).toBe(true);
    pick(dialog(), 'input[name="launch-account"][value="main"]');
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches[0]?.request).toEqual({ target: { kind: "project", id: "p-second" }, supervisor_cli: "claude", profile: "main" }));
  });

  it("refreshes changed accounts without losing the chosen project or workers", async () => {
    const options = { machines: [ATLAS], catalog: { projects: [project("ledger", "2026-10-28T00:00:00Z")], browse_roots: [] }, profiles: { claude: { installed: true, profiles: [{ name: "spare", logged_in: true, is_default: true }] } } };
    const { sheet: s, dialog } = sheet(options);
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    q(dialog(), '[data-launch-action="more"]').click();
    q(dialog(), '[data-launch-action="more"]').click();
    options.profiles.claude.profiles = [{ name: "replacement", logged_in: true, is_default: true }];
    s.accountsChanged("atlas");
    await flush();
    expect(dialog().querySelector('input[name="launch-account"][value="spare"]')).toBeNull();
    expect(account(dialog(), "replacement").checked).toBe(true);
    expect(q<HTMLInputElement>(dialog(), 'input[name="launch-project"]').checked).toBe(true);
    expect(q(dialog(), "[data-launch-workers]").textContent).toBe("2");
  });

  it("keeps a refused account on the supervisor step with its controls, and marks the step", async () => {
    const { sheet: s, calls, dialog } = sheet({ machines: [ATLAS], profiles: ACCOUNTS, catalog: CATALOG, result: { ok: false, status: 422, code: "not_logged_in", detail: "claude auth status: not logged in (profile main)" } });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"]');
    await flush();
    submit(dialog());
    const note = q(dialog(), '[data-launch-note="2"]');
    await vi.waitFor(() => expect(note.hidden).toBe(false));
    expect(shownSteps(dialog())).toEqual(["2"]);
    expect(q(dialog(), ".launch-steps").hidden).toBe(false);
    expect(machineState(dialog())).toBe("ok");
    expect(rail(dialog())[1]!.dataset.state).toBe("current");
    expect(rail(dialog())[1]!.hasAttribute("data-warn")).toBe(true);
    expect(dialog().querySelector("code, details")).toBeNull();
    await flush();
    expect(dialog().querySelector('input[name="launch-account"][value="main"]')).toBeNull();
    q(note, '[data-launch-action="sign-in"]').click();
    expect(calls.accounts).toEqual(["atlas"]);
    q(note, '[data-launch-action="use-account"]').click();
    expect(note.hidden).toBe(true);
    expect(rail(dialog())[1]!.hasAttribute("data-warn")).toBe(false);
    submit(dialog());
    await vi.waitFor(() => expect(calls.launches).toHaveLength(2));
    expect(calls.launches.map((launch) => launch.request.profile)).toEqual(["main", "support@petrastella.io"]);
  });

  it("hides local accounts, removes Direct bypass, and applies quota-balanced recommended_cli when gateway is enabled (cas-1d28)", async () => {
    const ready: GatewayRouteOption = {
      available: true,
      preselected: "gateway",
      clients: ["claude", "codex", "agy", "grok"],
      supervisor_clients: ["claude", "codex", "agy", "grok"],
    };
    const gwProfiles: LaunchProfiles = {
      claude: { installed: true, profiles: [] },
      codex: { installed: true, profiles: [] },
      agy: { installed: true, profiles: [] },
      grok: { installed: true, profiles: [] },
      gateway: ready,
      recommended_cli: "agy",
    };
    expect(routeStep({ ...ready, supervisor_clients: undefined }, undefined, "claude")).toMatchObject({ supervisor: false, enforced: true });
    expect(accountStep("claude", { status: "ready", data: gwProfiles }, "Atlas")).toEqual({ kind: "hidden" });

    let answer: (profiles: LaunchProfiles) => void = () => {};
    const routed = sheet({
      machines: [ATLAS],
      catalog: CATALOG,
      profiles: (target) => target ? new Promise<LaunchProfiles>((resolve) => { answer = resolve; }) : Promise.resolve(gwProfiles),
    });
    routed.sheet.open();
    await flush();
    expect(routed.dialog().querySelector('input[name="launch-account"]')).toBeNull();
    expect(routed.dialog().querySelectorAll('[data-launch-action="sign-in"]')).toHaveLength(0);
    expect(routed.dialog().querySelector('input[name="launch-route"][value="direct"]')).toBeNull();
    expect(q<HTMLInputElement>(routed.dialog(), 'input[name="launch-cli"][value="agy"]').checked).toBe(true);

    pick(routed.dialog(), 'input[name="launch-project"]');
    submit(routed.dialog());
    answer(gwProfiles);
    await vi.waitFor(() => expect(routed.calls.launches).toHaveLength(1));
    expect(routed.calls.launches[0].request).toEqual({ target: CAS_SRC, supervisor_cli: "agy", routing: "gateway" });
    const route = q(routed.dialog(), '[data-launch-step="2"] [data-testid="launch-route"]');
    expect(route.hidden).toBe(false);
    expect(route.querySelector('input[name="launch-route"][value="direct"]')).toBeNull();
    expect(q(route, '[data-testid="launch-route-gateway"]').textContent).toContain("Home gateway");
    expect(q(routed.dialog(), '[data-testid="launch-recap"]').textContent).toContain("Antigravity, through the home gateway");
    routed.sheet.close();
    document.body.innerHTML = "";

    const down = sheet({
      machines: [ATLAS],
      catalog: CATALOG,
      profiles: async () => ({
        ...gwProfiles,
        gateway: { ...ready, available: false, reason: "hub unreachable" },
      }),
      result: { ok: false, status: 422, code: "gateway_unavailable" },
    });
    down.sheet.open();
    await flush();
    pick(down.dialog(), 'input[name="launch-project"]');
    await flush();
    expect(down.dialog().querySelector('input[name="launch-account"]')).toBeNull();
    expect(down.dialog().querySelector('input[name="launch-route"][value="direct"]')).toBeNull();
    submit(down.dialog());
    await vi.waitFor(() => expect(q(down.dialog(), '[data-launch-note="2"] [data-launch-action="start-gateway"]')).not.toBeNull());
    expect(down.dialog().querySelector('[data-launch-action="use-direct"]')).toBeNull();
    expect(down.calls.launches[0].request).toEqual({ target: CAS_SRC, supervisor_cli: "agy", routing: "gateway" });
    down.sheet.close();
    document.body.innerHTML = "";

    const directOptIn = sheet({
      machines: [ATLAS],
      catalog: CATALOG,
      profiles: async (target) => ({
        ...ACCOUNTS,
        ...(target ? { gateway: { ...ready, preselected: "direct", available: false, reason: "hub unreachable" } } : {}),
      }),
      result: { ok: false, status: 422, code: "gateway_unavailable" },
    });
    directOptIn.sheet.open();
    await flush();
    pick(directOptIn.dialog(), 'input[name="launch-project"]');
    await flush();
    expect(directOptIn.dialog().querySelector('input[name="launch-route"][value="direct"]')).not.toBeNull();
    expect(launchRefusal({ status: 422, code: "gateway_unavailable" }, { cli: "claude", machine: "Atlas", gatewayEnforced: false }).actions).toContain("use-direct");
    expect(launchRefusal({ status: 422, code: "gateway_unavailable" }, { cli: "claude", machine: "Atlas", gatewayEnforced: true }).actions).not.toContain("use-direct");
    directOptIn.sheet.close();
    document.body.innerHTML = "";

    const failing = new Set(["p-broken"]);
    const switching = sheet({
      machines: [{ ...ATLAS, defaultCli: "codex" }],
      catalog: { ...CATALOG, projects: ["configured", "unset", "broken"].map((name) => project(name, "2026-09-27T00:00:00Z")) },
      profiles: async (target) => {
        const id = target?.kind === "project" ? target.id : "";
        if (failing.has(id)) throw new Error("offline");
        return { ...ACCOUNTS, ...(id === "p-configured" ? { recommended_cli: "grok" } : {}) };
      },
    });
    switching.sheet.open();
    await flush();
    const harnessFor = async (name: string) => {
      pick(switching.dialog(), `input[name="launch-project"][value="p-${name}"]`);
      await flush();
      return q<HTMLInputElement>(switching.dialog(), 'input[name="launch-cli"]:checked').value;
    };
    for (const [name, harness] of [["configured", "grok"], ["unset", "codex"], ["configured", "grok"], ["broken", "codex"], ["configured", "grok"]]) {
      expect(await harnessFor(name!), name).toBe(harness);
    }
    failing.add("p-configured");
    switching.sheet.accountsChanged("atlas");
    await flush();
    expect(q<HTMLInputElement>(switching.dialog(), 'input[name="launch-cli"]:checked').value).toBe("grok");
    failing.delete("p-configured");
    pick(switching.dialog(), 'input[name="launch-cli"][value="claude"]');
    for (const name of ["unset", "configured", "broken"]) expect(await harnessFor(name), name).toBe("claude");
    switching.sheet.close();
    document.body.innerHTML = "";
  });

  it("binds Start to the clicked project with its own route, starts nothing before that route is read, keeps it through a failed refresh, and says why a start stopped before it came up", async () => {
    const ready: GatewayRouteOption = { available: true, preselected: "gateway", clients: ["claude"], supervisor_clients: ["claude"] };
    const reason = "refusing to launch claude: the home gateway is not ready: hub unreachable";
    let release: (profiles: LaunchProfiles) => void = () => {};
    let gate: Promise<LaunchProfiles> | undefined = new Promise((resolve) => { release = resolve; });
    let fail = false;
    const { sheet: s, calls, dialog } = sheet({
      machines: [ATLAS],
      catalog: { projects: [project("first", "2026-09-27"), project("second", "2026-09-28")], browse_roots: [] },
      profiles: async (target) => {
        if (fail) throw new Error("busy");
        const wait = target && gate;
        if (wait) { gate = undefined; return wait; }
        return { ...ACCOUNTS, gateway: target?.kind === "project" && target.id === "p-second" ? { ...ready, preselected: "direct" } : ready };
      },
      ended: reason,
    });
    s.open();
    await flush();
    pick(dialog(), 'input[name="launch-project"][value="p-first"]');
    submit(dialog());
    pick(dialog(), 'input[name="launch-project"][value="p-second"]');
    release({ ...ACCOUNTS, gateway: ready });
    await flush();
    expect(calls.launches, "a Start waiting on the first project never launches the second").toEqual([]);
    pick(dialog(), 'input[name="launch-route"][value="direct"]');
    pick(dialog(), 'input[name="launch-project"][value="p-first"]');
    await flush();
    expect(q(dialog(), '[data-testid="launch-route-gateway"]').textContent, "the next project gets its own gateway enforcement").toContain("Home gateway");
    fail = true;
    pick(dialog(), 'input[name="launch-project"][value="p-second"]');
    await flush();
    expect(dialog().querySelector('input[name="launch-route"]'), "a failed first read inherits no route").toBeNull();
    submit(dialog());
    await vi.waitFor(() => expect(machineState(dialog())).toBe("refused"));
    expect(calls.launches, "a project whose route was never read starts nothing").toEqual([]);
    fail = false;
    q(dialog(), '[data-testid="launch-machine"] [data-launch-action="try-again"]').click();
    await vi.waitFor(() => expect(calls.launches).toHaveLength(1));
    await vi.waitFor(() => expect(machineState(dialog())).toBe("refused"));
    pick(dialog(), 'input[name="launch-project"][value="p-first"]');
    expect(machineState(dialog()), "another project starts with a clear machine line").toBe("ok");
    await flush();
    fail = true;
    s.accountsChanged("atlas");
    await flush();
    expect(q(dialog(), '[data-testid="launch-route-gateway"]').textContent, "a failed refresh keeps the gateway").toContain("Home gateway");
    submit(dialog());
    await vi.waitFor(() => expect(machineState(dialog())).toBe("refused"));
    expect(calls.launches.map(({ request }) => request)).toEqual([
      { target: { kind: "project", id: "p-second" }, supervisor_cli: "claude", profile: "main", routing: "direct" },
      { target: { kind: "project", id: "p-first" }, supervisor_cli: "claude", routing: "gateway" },
    ]);
    expect(calls.opened).toEqual([]);
    expect(q(dialog(), '[data-testid="launch-machine"] [data-launch-action="try-again"]')).not.toBeNull();
    expect(q(dialog(), ".launch-detail pre").textContent).toBe(reason);
  });
});

describe("re-pairing and session launch (cas-0e14 F29)", () => {
  it("names a dropped launch permission only when the old pairing had it and the new one does not", () => {
    expect(launchDropped([...CONTROL, "session-launch"], CONTROL)).toBe(true);
    expect(launchDropped([...CONTROL, "session-launch"], [...CONTROL, "session-launch"])).toBe(false);
    expect(launchDropped(CONTROL, CONTROL)).toBe(false);
    expect(launchDropped(undefined, CONTROL)).toBe(false);
  });

  it("warns before a code re-pair that starting sessions must be allowed again, and offers the link command that keeps it as its own code (cas-093d F02)", () => {
    const copy = repairStatus("Atlas · Linux", [...CONTROL, "session-launch"]);
    expect(copy).toContain("Atlas · Linux");
    expect(copy).toContain("Atlas · Linux");
    expect(copy, "the command is not set as prose").not.toContain("cas hub pair");
    expect(repairCommand([...CONTROL, "session-launch"], "https://hub.example")).toBe("cas hub pair --origin https://hub.example --scopes machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt,session:launch");
    expect(repairStatus("Atlas · Linux", CONTROL)).toContain("Atlas · Linux");
    expect(repairCommand(CONTROL, "https://hub.example")).toBeUndefined();
  });

  it("says plainly after a re-pair that starting sessions was not kept, and how to get it back", () => {
    const machineLabel = "Atlas · Linux";
    expect(launchDroppedNotice(machineLabel).detail).toContain(machineLabel);
  });
});

describe("New session sheet copy (cas-cee5, journey F31-F34)", () => {
  it("renders a command as whole tokens: breaks only at spaces and after a scope's comma", () => {
    const code = document.createElement("code");
    code.innerHTML = commandTokensMarkup("cas hub pair --origin https://hub.example --scopes machine:read,pane:input,session:launch");
    const pieces = [...code.querySelectorAll(".launch-command-piece")].map((piece) => piece.textContent);
    expect(pieces).toEqual(["cas", "hub", "pair", "--origin", "https://hub.example", "--scopes", "machine:read,", "pane:input,", "session:launch"]);
    expect(code.textContent).toBe("cas hub pair --origin https://hub.example --scopes machine:read,pane:input,session:launch");
    expect(code.querySelectorAll("wbr")).toHaveLength(2);
  });

});
