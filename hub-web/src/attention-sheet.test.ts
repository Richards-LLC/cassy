// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { createSheetHost, findByFocusKey, focusKey, modalAbove, returnRail, seatedRail, seatRail, sheetHost } from "./attention-sheet";

const RAIL = '<aside class="conversation-context" aria-label="Conversation context"><button class="context-sheet-close">×</button><section data-section="attention"><button class="dismiss">Dismiss</button></section><section data-section="progress"><h2 id="context-progress-heading">Tasks</h2><p class="context-sheet-where" id="context-sheet-where">cas-src on Atlas</p></section></aside>';

function page(): { app: HTMLElement; shell: HTMLElement; rail: HTMLElement } {
  document.body.innerHTML = `<div id="app"><div class="conversation-shell thread-open"><main class="conversation-main"></main>${RAIL}<div class="context-resize"></div></div></div>`;
  const app = document.querySelector<HTMLElement>("#app")!;
  return { app, shell: app.querySelector(".conversation-shell")!, rail: app.querySelector(".conversation-context")! };
}

describe("phone context sheet host (cas-9169)", () => {
  it("seats the rail in one dialog that a redraw leaves open, and gives the rail back to the shell", () => {
    const { app, shell, rail } = page();
    const host = createSheetHost(app);
    expect(sheetHost(document)).toBe(host);
    expect(host.nextElementSibling).toBe(app);

    seatRail(host, rail, "attention");
    expect(seatedRail(host)).toBe(rail);
    expect(shell.querySelector(".conversation-context")).toBeNull();
    expect(rail.getAttribute("role")).toBe("none");
    expect(rail.hasAttribute("aria-label")).toBe(false);
    expect(host.dataset.section).toBe("attention");
    expect(host.getAttribute("aria-label")).toBeTruthy();

    app.innerHTML = `<div class="conversation-shell thread-open"><main class="conversation-main"></main>${RAIL}<div class="context-resize"></div></div>`;
    const nextShell = app.querySelector<HTMLElement>(".conversation-shell")!;
    const next = app.querySelector<HTMLElement>(".conversation-context")!;
    seatRail(host, next, "attention");
    expect(sheetHost(document)).toBe(host);
    expect(host.querySelectorAll(".conversation-context")).toHaveLength(1);
    expect(seatedRail(host)).toBe(next);
    expect(rail.isConnected).toBe(false);
    next.querySelector<HTMLElement>(".dismiss")!.focus();
    seatRail(host, next, "attention");
    expect(document.activeElement).toBe(next.querySelector(".dismiss"));

    returnRail(host, nextShell);
    expect(seatedRail(host)).toBeNull();
    expect(next.parentElement).toBe(nextShell);
    expect(next.nextElementSibling).toBe(nextShell.querySelector(".context-resize"));
    expect(next.hasAttribute("role")).toBe(false);
    expect(next.getAttribute("aria-label")).toBeTruthy();
  });

  it("names the Tasks section differently and describes it by whose tasks they are", () => {
    const { app, rail } = page();
    const host = createSheetHost(app);
    seatRail(host, rail, "attention");
    const attentionName = host.getAttribute("aria-label");
    expect(host.hasAttribute("aria-describedby")).toBe(false);
    seatRail(host, rail, "progress");
    expect(host.dataset.section).toBe("progress");
    expect(host.getAttribute("aria-label")).not.toBe(attentionName);
    expect(host.getAttribute("aria-describedby")).toBe("context-sheet-where");
    seatRail(host, rail, "attention");
    expect(host.hasAttribute("aria-describedby")).toBe(false);
  });

  it("counts a dialog outside the sheet as above it, and its own nested dialog as not", () => {
    const { app, rail } = page();
    const host = createSheetHost(app);
    seatRail(host, rail, "progress");
    host.setAttribute("open", "");
    expect(modalAbove(host)).toBe(false);
    const nested = document.createElement("dialog"); nested.setAttribute("open", ""); rail.append(nested);
    expect(modalAbove(host)).toBe(false);
    const palette = document.createElement("dialog"); palette.setAttribute("open", ""); app.append(palette);
    expect(modalAbove(host)).toBe(true);
    palette.removeAttribute("open");
    expect(modalAbove(host)).toBe(false);
  });

  it("finds the same notice's control again after a redraw, never a look-alike (cas-a5c6 QA rounds 2 and 3)", () => {
    const { rail } = page();
    const section = rail.querySelector("section")!;
    const notice = (id: string) => `<article data-attention-id="${id}"><button data-role="dismiss">Dismiss</button></article>`;
    section.innerHTML = notice("A") + notice("B");
    const key = focusKey(section.querySelector<HTMLElement>("[data-attention-id='B'] button")!);
    section.innerHTML = notice("NEW") + notice("A") + notice("B");
    const found = findByFocusKey(rail, key, () => true)!;
    expect(found.closest<HTMLElement>("[data-attention-id]")!.dataset.attentionId).toBe("B");
    section.innerHTML = notice("NEW") + notice("A");
    expect(findByFocusKey(rail, key, () => true)).toBeUndefined();
    section.innerHTML = '<button class="row-action">A</button><button class="row-action">B</button>';
    const shared = focusKey(section.querySelector<HTMLElement>("button")!);
    expect(findByFocusKey(rail, shared, () => true)).toBeUndefined();
    section.innerHTML = '<button class="row-action">A</button>';
    expect(findByFocusKey(rail, shared, () => true)).toBe(section.querySelector("button"));
    const trigger = (row: string) => `<button class="fleet-ops-trigger" data-fleet-focus="agent:${row}:trigger">${row}</button>`;
    section.innerHTML = trigger("a") + trigger("b");
    const second = focusKey(section.querySelectorAll<HTMLElement>("button")[1]!);
    section.innerHTML = trigger("c") + trigger("b");
    expect(findByFocusKey(rail, second, () => true)).toBe(section.querySelectorAll("button")[1]);
  });
});
