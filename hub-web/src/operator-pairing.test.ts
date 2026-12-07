// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { AuthenticationError, HubRequestError } from "./connection";
import { pairingExpired, qrPath, requestOperatorPairing, type PairingCard } from "./operator-pairing";
import { openPairingDialog, renderPairingCard } from "./operator-pairing-view";
import { threadModel } from "./thread-model";

// jsdom has no modal dialog: the stubs open and close it and fire `close` as a browser does.
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { if (!this.open) return; this.open = false; this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.body.innerHTML = ""; });

const answer = { url: "https://hub.example/pair?t=abc", expires_at: "2026-12-07T13:48:00Z", origin: "https://laptop.tail.ts.net", scopes: ["machine-read", "session-read", "pane-read"], qr: { size: 3, modules: "101010101" } };
const dialog = () => document.querySelector<HTMLDialogElement>("dialog.pairing-dialog")!;
const originField = () => dialog().querySelector<HTMLInputElement>("input[name=origin]")!;
const button = (name: string) => [...dialog().querySelectorAll("button")].find((node) => node.textContent === name)!;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function opened(create: (origin: string) => Promise<string | undefined>) {
  openPairingDialog(document, { machine: "Atlas", origin: "https://laptop.tail.ts.net/", create });
}

describe("Commander pairing links (cas-b5c8)", () => {
  it("sends nothing until Create link, then exactly the read-only scopes for the trimmed origin", async () => {
    const send = vi.fn(async () => answer);
    const create = vi.fn((origin: string) => requestOperatorPairing(origin, "Atlas", send).then((outcome) => "error" in outcome ? outcome.error : undefined));

    opened(create);
    expect(dialog().textContent).toContain("machine:read, session:read, pane:read");
    button("Cancel").click();
    expect(dialog()).toBeNull();
    expect(send).not.toHaveBeenCalled();

    opened(create);
    dialog().dispatchEvent(new Event("cancel", { cancelable: true }));
    expect(send).not.toHaveBeenCalled();

    opened(create);
    button("Create link").click();
    await settle();
    expect(send).toHaveBeenCalledTimes(1);
    expect(send).toHaveBeenCalledWith({ origin: "https://laptop.tail.ts.net", scopes: ["machine-read", "session-read", "pane-read"] });
    expect(dialog()).toBeNull();
  });

  it("keeps the dialog open and says why when the machine refuses", async () => {
    for (const [failure, words] of [
      [new AuthenticationError("scope-mismatch", "scope denied"), "lacks the pane:input permission"],
      [new HubRequestError("POST failed (400)", 400, "invalid_origin", "Enter the address the other device opens Commander at"), "Enter the address the other device"],
    ] as const) {
      const send = vi.fn(async () => { throw failure; });
      opened((origin) => requestOperatorPairing(origin, "Atlas", send).then((outcome) => "error" in outcome ? outcome.error : undefined));
      dialog().querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await settle();
      expect(dialog().open).toBe(true);
      expect(dialog().querySelector("[role=status]")!.textContent).toContain(words);
      expect((button("Create link") as HTMLButtonElement).disabled).toBe(false);
      dialog().remove();
    }
    const create = vi.fn(async () => undefined);
    opened(create);
    originField().value = "laptop";
    dialog().querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    expect(create).not.toHaveBeenCalled();
  });

  it("shows the link and QR while it works and neither once it has expired", () => {
    const node = document.createElement("div");
    const handlers = { copy: vi.fn(async () => true), dismiss: vi.fn(), again: vi.fn() };
    const card: PairingCard = { url: answer.url, expiresAt: Date.parse(answer.expires_at), origin: answer.origin, machine: "Atlas", qr: answer.qr, expired: false };

    renderPairingCard(node, card, handlers);
    expect(node.querySelector("[data-testid=pairing-link]")!.textContent).toBe(answer.url);
    expect(node.querySelector("svg.pairing-qr path")!.getAttribute("d")).toBe(qrPath(answer.qr));
    [...node.querySelectorAll("button")].find((control) => control.textContent === "Copy link")!.click();
    expect(handlers.copy).toHaveBeenCalledWith(answer.url);

    renderPairingCard(node, { ...card, expired: true }, handlers);
    expect(node.textContent).toContain("Expired");
    expect(node.querySelector("[data-testid=pairing-link], svg")).toBeNull();
    [...node.querySelectorAll("button")].find((control) => control.textContent === "Create a new link")!.click();
    expect(handlers.again).toHaveBeenCalledTimes(1);
    expect(pairingExpired(card, card.expiresAt - 1)).toBe(false);
    expect(pairingExpired(card, card.expiresAt)).toBe(true);
  });

  it("draws one rectangle per run of dark modules, and puts the card last in a thread, outside its history", () => {
    expect(qrPath({ size: 3, modules: "110011001" })).toBe("M0 0h2v1h-2zM1 1h2v1h-2zM2 2h1v1h-1z");
    const card: PairingCard = { url: "u", expiresAt: 1, origin: "o", machine: "m", qr: answer.qr, expired: false };
    const items = threadModel([], { pairing: card });
    expect(items.map((item) => item.type)).toEqual(["pairing"]);
  });
});
