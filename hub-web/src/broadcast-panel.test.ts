// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { BroadcastSheet, type BroadcastHost, type BroadcastPreview, type BroadcastRecipient } from "./broadcast-panel";
import { AuthenticationError, HubRequestError } from "./connection";
import type { Scope } from "./types";

beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function() { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function() { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.body.innerHTML = ""; });

const CONTROL: Scope[] = ["pane-input", "message-send"];
const preview = (ownership: BroadcastPreview["ownership"], ...sessions: string[]): BroadcastPreview => ({
  ownership, count: sessions.length,
  supervisors: sessions.map(session => ({ session, started_at: "2026-12-24T12:00:00Z", supervisor: `${session}-lead`, project: `${session}-project` })),
});
const $ = <T extends HTMLElement = HTMLElement>(selector: string) => document.querySelector<T>(selector);
const machineText = (id: string) => $(`[data-machine="${id}"]`)!.textContent;
const chip = (session: string) => $(`[data-session="${session}"] .status-chip`)?.textContent;
const sendButton = () => $<HTMLButtonElement>('[data-act="send"]')!;
const summary = () => $(".broadcast-summary")!.textContent;
function type(text: string) {
  $<HTMLTextAreaElement>("textarea")!.value = text;
  $("textarea")!.dispatchEvent(new Event("input", { bubbles: true }));
}
async function open(previews: Record<string, () => Promise<BroadcastPreview>>, send: BroadcastHost["send"], scopes: Record<string, Scope[]> = {}) {
  const host = {
    machines: () => Object.keys(previews).map(id => ({ id, label: id.toUpperCase(), scopes: scopes[id] ?? CONTROL })),
    preview: vi.fn((id: string) => previews[id]!()),
    send: vi.fn(send),
    confirmed: vi.fn(),
  };
  const sheet = new BroadcastSheet(host);
  sheet.open();
  await vi.waitFor(() => expect(summary()).not.toContain("Finding"));
  return { host, sheet };
}

it("lists every target and why a machine is left out, and sends only on a confirmed message", async () => {
  const { host } = await open({
    linux: async () => preview("local_pairing", "alpha", "beta"),
    mac: async () => preview("account", "gamma"),
    ben: async () => preview("none"),
    old: async () => { throw new HubRequestError("404", 404); },
    away: async () => { throw new TypeError("offline"); },
    viewer: async () => preview("account", "never"),
  }, async (_id, request) => ({ recipients: request.targets.map(({ session }) => ({ session, status: "delivered" })) }), { viewer: ["pane-read"] });

  expect(summary()).toBe("Goes to 3 live supervisors on 2 machines");
  expect(machineText("linux")).toContain("Local pairing, not enrolled in an account");
  expect(machineText("linux")).toContain("alpha-project");
  expect(machineText("ben")).toContain("Belongs to an account this browser is not enrolled in");
  expect(machineText("old")).toContain("Needs a Cassy update");
  expect(machineText("away")).toContain("Couldn't be reached");
  expect(machineText("viewer")).toContain("without message access");
  expect(host.preview).not.toHaveBeenCalledWith("viewer", expect.anything());

  sendButton().click();
  expect(host.send).not.toHaveBeenCalled();
  type("  Pause merges  ");
  expect(sendButton().textContent).toBe("Confirm and send to 3");
  sendButton().click();
  sendButton().click();
  await vi.waitFor(() => expect(summary()).toBe("Delivered: 3"));
  expect(host.send.mock.calls.map(([id, request]) => [id, request.text, request.targets.map(target => target.session)]))
    .toEqual([["linux", "Pause merges", ["alpha", "beta"]], ["mac", "Pause merges", ["gamma"]]]);
});

it("shows each recipient's own result and retries a lost answer under the same reference", async () => {
  let answers = 0;
  const { host } = await open({
    linux: async () => preview("local_pairing", "alpha", "beta", "delta", "epsilon"),
    mac: async () => preview("account", "gamma"),
    revoked: async () => preview("account", "zeta"),
  }, async id => {
    if (id === "revoked") throw new AuthenticationError("scope-mismatch", "refused");
    if (id === "mac" && ++answers === 1) throw new TypeError("connection lost");
    const recipients: BroadcastRecipient[] = id === "mac" ? [{ session: "gamma", status: "delivered" }] : [
      { session: "alpha", status: "delivered" }, { session: "beta", status: "offline" },
      { session: "delta", status: "queued" }, { session: "epsilon", status: "failed", detail: "Could not be saved" },
    ];
    return { recipients };
  });
  type("Status?");
  sendButton().click();
  await vi.waitFor(() => expect(summary()).toBe("Delivered: 1 · Offline, not sent: 1 · Queued: 1 · Failed, not sent: 2 · No answer: 1"));
  expect(["alpha", "beta", "delta", "epsilon", "gamma", "zeta"].map(chip))
    .toEqual(["Delivered", "Offline, not sent", "Queued", "Failed, not sent", "No answer", "Failed, not sent"]);
  expect($('[data-session="epsilon"]')!.textContent).toContain("Could not be saved");

  $('[data-act="retry"]')!.click();
  await vi.waitFor(() => expect(chip("gamma")).toBe("Delivered"));
  const [first, again] = host.send.mock.calls.filter(([id]) => id === "mac").map(([, request]) => request);
  expect(again).toEqual(first);
  expect(host.send).toHaveBeenCalledTimes(4);
  expect(host.confirmed).toHaveBeenCalledOnce();
  expect($('[data-act="retry"]')).toBeNull();
});

it("keeps a draft and a running send when the sheet closes", async () => {
  let finish!: () => void;
  const { host, sheet } = await open({ linux: async () => preview("account", "alpha") },
    () => new Promise(resolve => { finish = () => resolve({ recipients: [{ session: "alpha", status: "delivered" }] }); }));
  type("Resume");
  $('[data-act="close"]')!.click();
  sheet.open();
  await vi.waitFor(() => expect(sendButton().getAttribute("aria-disabled")).toBe("false"));
  expect($<HTMLTextAreaElement>("textarea")!.value).toBe("Resume");
  sendButton().click();
  $('[data-act="close"]')!.click();
  sheet.open();
  expect(summary()).toBe("Sending…");
  finish();
  await vi.waitFor(() => expect(chip("alpha")).toBe("Delivered"));
  expect(host.send).toHaveBeenCalledOnce();
  $('.dialog-actions [data-act="close"]')!.click();
  sheet.open();
  expect($<HTMLTextAreaElement>("textarea")!.value).toBe("");
});
