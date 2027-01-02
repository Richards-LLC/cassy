// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { HubRequestError } from "./connection";
import type { GuideEntry, GuidePlan, GuideProject } from "./guide-model";
import { GUIDE_SETUP_COMMAND, GuideSheet, type GuideHost } from "./guide-panel";
import type { Scope } from "./types";

const CONTROL: Scope[] = ["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt"];
const OZER: GuideProject = {
  slug: "ozer", name: "Ozer", repo: "Richards-LLC/ozer-health", classification: "legacy", classification_reason: "Core project",
  scope: "client", cassy_project_id: "github.com/richards-llc/ozer-health", primary_owner: "Daniel V", backup_owner: "TBD", slack_channel: "ozer-internal",
  vaults: { dev: "ps-ozer-dev", prod: "ps-ozer-prod" }, service_account: "sa-ps-ozer-dev", env_files: [".env.op"], docs: [], rehearsal_status: "unverified",
  strings: [{ key: "staging_url", label: "Staging URL", value: "https://staging.ozer.example", kind: "url" }],
};
const SCAN: GuideEntry["scan"] = { repo: "Richards-LLC/ozer-health", workflows: [], targets: [], identifiers: [], env: { files: [".env.op"], declared: [], referenced: 0, missing: {} }, docs: [], notes: [] };
// What the hub sends: a linked project with a checkout on the machine carries its scan; one without has scan null and no drift.
const entry = (project: GuideProject = OZER, revision = "r1", scan: GuideEntry["scan"] = SCAN): GuideEntry => ({ revision, state: "linked", project, scan, scan_error: null, drift: [] });

const plan = (item = entry()): GuidePlan => ({ entry: item, revision: "shared-1", evidence: "checkout-1", capabilities: ["preview", "apply", "sync"], infra: { sources: [], services: [] }, status: "preview", changed: [], missing: ["backup_owner"], vaults: [], recovery: null });

beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function() { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function() { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.body.innerHTML = ""; });

function setup(overrides: Partial<GuideHost> = {}, scopes: Scope[] = [...CONTROL, "factory-operate"]) {
  const machine = { id: "atlas", label: "atlas", scopes };
  const host: GuideHost = {
    machines: () => [machine],
    list: vi.fn(async () => ({ projects: [entry()], importable: [] })),
    project: vi.fn(async () => entry()),
    onboard: vi.fn(async () => plan()),
    save: vi.fn(async (_machine, body) => entry(body.project, "r2")),
    allowEditing: vi.fn(async () => { machine.scopes = [...machine.scopes, "factory-operate"]; }),
    copy: vi.fn(async () => {}),
    ...overrides,
  };
  new GuideSheet(host).open();
  return host;
}
const $ = <T extends HTMLElement = HTMLElement>(selector: string) => document.querySelector<T>(selector)!;
const shown = (selector: string) => vi.waitFor(() => { const node = document.querySelector<HTMLElement>(selector); expect(node).not.toBeNull(); return node!; });
const type = (name: string, value: string) => { const input = $<HTMLInputElement>(`[name="${name}"]`); input.value = value; input.dispatchEvent(new Event("input", { bubbles: true })); };
async function editOzer(read?: () => Promise<void>) {
  (await shown('[data-open="github.com/richards-llc/ozer-health"]')).click();
  await read?.();
  await vi.waitFor(() => expect($<HTMLButtonElement>('[data-act="edit"]').disabled).toBe(false));
  $('[data-act="edit"]').click();
  await shown("form.guide-form");
}
const submit = () => $<HTMLFormElement>("form.guide-form").dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));

it("names the setup command when the machine has no Guide checkout", async () => {
  const host = setup({ list: vi.fn(async () => { throw new HubRequestError("GET /v1/guide/projects failed (503)", 503, "not_configured"); }) });
  const callout = await shown('[data-testid="guide-setup"]');
  expect(callout.textContent).toContain("not set up on atlas");
  expect(document.querySelector('[data-act="import"]')).toBeNull();
  callout.querySelector<HTMLButtonElement>("[data-copy]")!.click();
  expect(host.copy).toHaveBeenCalledWith(GUIDE_SETUP_COMMAND);
});

it("offers edit only with the editing permission and a checkout on the machine", async () => {
  const elsewhere = entry({ ...OZER, slug: "violet", name: "Violet", cassy_project_id: "github.com/richards-llc/violet" }, "r1", null);
  const host = setup({
    list: vi.fn(async () => ({ projects: [entry(), elsewhere], importable: [] })),
    project: vi.fn(async (_machine, key) => key === OZER.cassy_project_id ? entry() : elsewhere),
  }, CONTROL);
  (await shown('[data-open="github.com/richards-llc/ozer-health"]')).click();
  await shown('[data-testid="guide-read-only"]');
  expect($<HTMLButtonElement>('[data-act="edit"]').disabled).toBe(true);
  $('[data-act="allow"]').click();
  await vi.waitFor(() => expect($<HTMLButtonElement>('[data-act="edit"]').disabled).toBe(false));
  expect(host.allowEditing).toHaveBeenCalledWith("atlas");
  expect(document.querySelector('[data-testid="guide-read-only"]')).toBeNull();

  $('[data-act="back"]').click();
  (await shown('[data-open="github.com/richards-llc/violet"]')).click();
  await shown('[data-testid="guide-unregistered"]');
  expect($<HTMLButtonElement>('[data-act="edit"]').disabled).toBe(true);
  expect(document.querySelector('[data-testid="guide-drift-clear"]')).toBeNull();
});

it.each(["unsupported", "auth_required"] as const)("keeps local editing available when sharing is %s", async status => {
  const host = setup({ onboard: vi.fn(async () => ({ ...plan(), status, capabilities: ["preview"], revision: null, recovery: "Check Hitchhiker on atlas" })) });
  await editOzer();
  expect($(".guide-callout").textContent).toContain("Check Hitchhiker on atlas");
  expect(document.querySelector('[data-act="review"]')).toBeNull();
  type("backup_owner", "Priya N");
  submit();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain("Nothing shared"));
  expect(host.save).toHaveBeenCalledWith("atlas", expect.objectContaining({ base_revision: "r1" }));
});

it.each(["revision", "evidence"])("stops review when only the shared %s changed", async key => {
  const onboard = vi.fn<GuideHost["onboard"]>().mockResolvedValueOnce(plan())
    .mockResolvedValue({ ...plan(), [key]: "changed" });
  const host = setup({ onboard });
  await editOzer();
  type("backup_owner", "Priya N");
  $('[data-act="review"]').click();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain("Review the changes again"));
  expect($<HTMLInputElement>('[name="backup_owner"]').value).toBe("Priya N");
  expect(document.querySelector('[data-act="sync"]')).toBeNull();
  expect(host.save).not.toHaveBeenCalled();
});

it("names why a sync was refused and keeps the edit", async () => {
  const reason = "this project's saved 1Password token is not usable";
  const onboard = vi.fn<GuideHost["onboard"]>(async (_machine, body) => {
    if (body.action === "preview") return plan(entry(body.project ?? OZER));
    throw new HubRequestError("POST /v1/guide/save failed (503)", 503, "unsafe", undefined, { error: "unsafe", reason });
  });
  setup({ onboard });
  await editOzer();
  type("backup_owner", "Priya N");
  $('[data-act="review"]').click();
  (await shown('[data-act="sync"]')).click();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain(reason));
  expect($(".guide-notice").textContent).not.toContain("synced");
  expect($<HTMLInputElement>('[name="backup_owner"]').value).toBe("Priya N");
});

it("keeps the operator's edit and brings in the machine's when a save is stale", async () => {
  const fresh = entry({ ...OZER, backup_owner: "Sam K", slack_channel: "ozer-ops" }, "r2");
  const save = vi.fn<GuideHost["save"]>().mockRejectedValueOnce(new HubRequestError("POST /v1/guide/save failed (409)", 409, "stale")).mockImplementation(async (_machine, body) => entry(body.project, "r3"));
  const onboard = vi.fn<GuideHost["onboard"]>().mockResolvedValueOnce(plan()).mockResolvedValue(plan(fresh));
  setup({ save, onboard });
  await editOzer();
  type("backup_owner", "Priya N");
  submit();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain("You both changed Backup owner"));
  expect($<HTMLInputElement>('[name="backup_owner"]').value).toBe("Priya N");
  expect($<HTMLInputElement>('[name="slack_channel"]').value).toBe("ozer-ops");
  submit();
  await vi.waitFor(() => expect(save).toHaveBeenCalledTimes(2));
  expect(save.mock.calls[1]![1]).toMatchObject({ base_revision: "r2", project: { classification: "legacy", backup_owner: "Priya N", slack_channel: "ozer-ops" } });
});

it("holds a save until required fields and link addresses are filled in", async () => {
  // A hand-edited directory can hold an address with no scheme: it reads as text, and the form asks for a real one.
  const item = entry({ ...OZER, docs: [{ title: "Runbook", url: "docs.example/runbook", link_status: "verified" }] });
  const onboard = vi.fn<GuideHost["onboard"]>(async (_, body) => {
    if (!body.project) return plan(item);
    const edited = entry(body.project);
    edited.drift = [{ kind: "link_broken", subject: "Runbook", message: "runbook.md is missing", evidence: "runbook.md" }];
    return { ...plan(edited), evidence: "edited-link" };
  });
  const host = setup({ project: vi.fn(async () => item), onboard });
  await editOzer(async () => expect((await shown(".guide-item-link")).querySelector("a")).toBeNull());
  type("backup_owner", "   ");
  submit();
  const owner = $<HTMLInputElement>('[name="backup_owner"]'), link = $<HTMLInputElement>('[name="docs[0].url"]');
  expect(owner.getAttribute("aria-invalid")).toBe("true");
  expect(link.getAttribute("aria-invalid")).toBe("true");
  expect(document.activeElement).toBe(owner);
  expect(host.save).not.toHaveBeenCalled();

  type("backup_owner", "Priya N");
  const url = "https://github.com/Richards-LLC/ozer-health/blob/main/runbook.md";
  type("docs[0].url", url);
  $('[data-act="review"]').click();
  expect((await shown('[data-testid="guide-drift"]')).textContent).toContain("runbook.md is missing");
  $('[data-act="revise"]').click();
  submit();
  await vi.waitFor(() => expect(host.save).toHaveBeenCalledTimes(1));
  expect(vi.mocked(host.save).mock.calls[0]![1]).toMatchObject({ project: { backup_owner: "Priya N", docs: [{ url }] } });
});

it("clears a rejected credential and never repeats it", async () => {
  const secret = ["sk", "live", "NotARealKeyButShapedLikeOne"].join("_"); // assembled so secret scanners do not match the fixture
  const save = vi.fn<GuideHost["save"]>().mockRejectedValueOnce(new HubRequestError("POST /v1/guide/save failed (422)", 422, "secret", undefined, { error: "secret", field: "strings[0].value" })).mockImplementation(async (_machine, body) => entry(body.project, "r2"));
  const onboard = vi.fn<GuideHost["onboard"]>().mockResolvedValueOnce(plan())
    .mockRejectedValue(new HubRequestError("POST /v1/guide/save failed (422)", 422, "secret", undefined, { error: "secret", field: "checkout evidence" }));
  setup({ save, onboard });
  await editOzer();
  type("strings[0].value", secret);
  submit();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain("looked like a credential"));
  const field = $<HTMLInputElement>('[name="strings[0].value"]');
  expect(field.value).toBe("");
  expect(field.getAttribute("aria-invalid")).toBe("true");
  expect(document.body.innerHTML).not.toContain(secret);
  type("strings[0].value", "https://staging.ozer.example"); // the cleared value is required, so the save waits for its replacement
  $('[data-act="review"]').click();
  await vi.waitFor(() => expect($(".guide-notice").textContent).toContain("Your edits are still here"));
  submit();
  await vi.waitFor(() => expect(save).toHaveBeenCalledTimes(2));
  expect(save.mock.calls[1]![1].project).toEqual(OZER);
  expect(JSON.stringify(save.mock.calls[1])).not.toContain(secret);
});
