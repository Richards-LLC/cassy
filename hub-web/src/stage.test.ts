// @vitest-environment jsdom
import { existsSync } from "node:fs";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import type { ArtifactViewResult } from "./artifact-open";
import { openStage, registerStageViewer, type StageItem } from "./stage";

// The PDF viewer's contract without pdf.js: it draws into the viewport it was given once its bytes arrive, unless it was unmounted first.
const pdf = vi.hoisted(() => ({ mounted: 0, arrive: () => {}, unmount: vi.fn() }));
vi.mock("./rich-pdf", () => ({
  mountPdfViewer: (viewport: HTMLElement) => {
    let left = false; pdf.mounted += 1;
    const ready = new Promise<void>(resolve => { pdf.arrive = () => { if (!left && viewport.isConnected) viewport.replaceChildren("PDF pages"); resolve(); }; });
    return { ready, unmount: () => { left = true; pdf.unmount(); } };
  },
}));

// jsdom has no modal dialog: the stubs open and close it and fire `close` as a browser does.
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { if (!this.open) return; this.open = false; this.dispatchEvent(new Event("close")); };
  // A viewer that draws the item's name once the machine has answered for it.
  registerStageViewer("note", async (viewport, item, host) => {
    const url = await host.url();
    const note = document.createElement("p"); note.textContent = `${item.file.name} at ${url}`;
    viewport.replaceChildren(note);
  });
});
afterEach(() => { document.querySelector<HTMLDialogElement>("dialog.stage")?.close(); document.body.replaceChildren(); vi.restoreAllMocks(); });

const view = (name: string): ArtifactViewResult => ({ ok: true, view: { artifact_id: name, url: `https://files.example/${name}` } });
function item(name: string, more: Partial<StageItem> = {}): StageItem {
  return { kind: "note", file: { artifact_id: name, name, mime: "text/plain", size_bytes: 1, sha256: "" }, fetchView: async () => view(name), ...more };
}
function page() {
  const scroller = document.createElement("div"), opener = document.createElement("button");
  scroller.append(opener); document.body.append(scroller);
  return { scroller, opener };
}
const stage = () => document.querySelector<HTMLDialogElement>("dialog.stage")!;
const text = (selector: string) => stage().querySelector(selector)!.textContent;
const key = (name: string) => stage().dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
const ready = () => vi.waitFor(() => expect(stage().dataset.state).toBe("ready"));

it("walks a turn by arrow keys and the filmstrip, says n / N, and Escape returns focus and scroll to the opener", async () => {
  const { scroller, opener } = page();
  scroller.scrollTop = 120; opener.focus();
  openStage(opener, [item("one.txt"), item("two.txt"), item("three.txt")], 0);
  await ready();
  const dialog = stage(), tiles = [...dialog.querySelectorAll<HTMLButtonElement>(".stage-tile")];
  expect(dialog.open).toBe(true);
  // The dialog is named by the item it shows; focus starts on Close, a control.
  expect(document.getElementById(dialog.getAttribute("aria-labelledby")!)!.textContent).toBe("one.txt");
  expect(document.activeElement?.textContent).toBe("Close");
  expect(text(".stage-position")).toBe("1 / 3");
  expect(text(".stage-viewport")).toBe("one.txt at https://files.example/one.txt");
  expect(tiles.map(tile => tile.getAttribute("aria-current"))).toEqual(["true", null, null]);
  expect(tiles[1]!.getAttribute("aria-label")).toBe("two.txt, 2 of 3");

  key("ArrowRight"); await ready();
  expect(text(".stage-title")).toBe("two.txt");
  expect(text(".stage-position")).toBe("2 / 3");
  expect(tiles.map(tile => tile.getAttribute("aria-current"))).toEqual([null, "true", null]);
  tiles[2]!.click(); await ready();
  expect(text(".stage-position")).toBe("3 / 3");
  expect(text(".stage-viewport")).toContain("three.txt");
  // The turn ends; it does not wrap.
  key("ArrowRight");
  expect(text(".stage-position")).toBe("3 / 3");
  key("ArrowLeft"); await ready();
  expect(text(".stage-position")).toBe("2 / 3");

  scroller.scrollTop = 0;
  dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
  expect(document.querySelector("dialog.stage")).toBeNull();
  expect(document.activeElement).toBe(opener);
  expect(scroller.scrollTop).toBe(120);
});

it("says a failure in the well with Try again, sends an item without a viewer to Open original, and opens the stored copy in a tab", async () => {
  const { opener } = page();
  let refused = true;
  const tab = { opener: {} as unknown, document: { title: "", body: { textContent: "" } }, location: { href: "" }, close: vi.fn() };
  const open = vi.spyOn(window, "open").mockReturnValue(tab as unknown as Window);
  const original = vi.fn(async () => view("stored-copy"));
  openStage(opener, [
    item("flaky.txt", { fetchView: async () => refused ? { ok: false, status: 404 } : view("flaky.txt"), fetchOriginal: original }),
    item("bundle.zip", { kind: undefined, file: { artifact_id: "bundle.zip", name: "bundle.zip", mime: "application/zip", size_bytes: 1, sha256: "" } }),
  ], 0);
  await vi.waitFor(() => expect(stage().dataset.state).toBe("failed"));
  const retry = stage().querySelector<HTMLButtonElement>(".stage-retry")!;
  expect(text(".stage-status")).toContain("flaky.txt");
  expect(retry.hidden).toBe(false);
  refused = false; retry.click(); await ready();
  expect(text(".stage-viewport")).toContain("flaky.txt");
  expect(text(".stage-status")).toBe("");

  [...stage().querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === "Open original")!.click();
  await vi.waitFor(() => expect(tab.location.href).toBe("https://files.example/stored-copy"));
  expect(open).toHaveBeenCalledWith("about:blank", "_blank");
  expect(tab.opener).toBeNull();
  expect(original).toHaveBeenCalledTimes(1);

  key("ArrowRight");
  await vi.waitFor(() => expect(stage().dataset.state).toBe("failed"));
  expect(text(".stage-status")).toContain("bundle.zip");
  expect(retry.hidden).toBe(true);
});

it("never lets a viewer the Stage has left draw over its successor, and a later registration replaces an earlier one", async () => {
  const { opener } = page();
  let answer!: (result: ArtifactViewResult) => void;
  const slow = item("slow.txt", { fetchView: () => new Promise<ArtifactViewResult>(resolve => { answer = resolve; }) });
  openStage(opener, [slow, item("fast.txt")], 0);
  expect(stage().dataset.state).toBe("loading");
  key("ArrowRight"); await ready();
  answer(view("slow.txt"));
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(text(".stage-title")).toBe("fast.txt");
  expect(text(".stage-viewport")).toBe("fast.txt at https://files.example/fast.txt");
  expect(stage().dataset.state).toBe("ready");

  // Opening again replaces the Stage; the viewer registered last for a kind is the one that draws.
  const unmount = vi.fn();
  registerStageViewer("first-then-second", viewport => { viewport.textContent = "first"; });
  registerStageViewer("first-then-second", viewport => { viewport.textContent = "second"; return { unmount, help: "S save" }; });
  openStage(opener, [item("later.txt", { kind: "first-then-second" })], 0);
  await ready();
  expect(document.querySelectorAll("dialog.stage")).toHaveLength(1);
  expect(text(".stage-viewport")).toBe("second");
  expect(text(".stage-help")).toContain("S save");
  // One item needs no filmstrip.
  expect(stage().querySelector<HTMLElement>(".stage-filmstrip")!.hidden).toBe(true);
  stage().close();
  expect(unmount).toHaveBeenCalledTimes(1);
});

it("stops an item left while it loads, and gives it nowhere to draw over its successor", async () => {
  const { opener } = page();
  const typed = (name: string, mime: string) => item(name, { kind: undefined, file: { artifact_id: name, name, mime, size_bytes: 1, sha256: "" } });
  const settle = () => new Promise(resolve => setTimeout(resolve, 0));
  const successor = async () => {
    await settle();
    expect(text(".stage-title")).toBe("shot.txt");
    expect(text(".stage-viewport")).toBe("shot.txt at https://files.example/shot.txt");
    expect(text(".stage-tools")).toBe("");
    expect(stage().dataset.state).toBe("ready");
  };

  // A PDF still downloading when the reader steps on: the step stops it, and its pages never arrive in the next item's well.
  openStage(opener, [typed("report.pdf", "application/pdf"), item("shot.txt")], 0);
  await vi.waitFor(() => expect(pdf.mounted).toBe(1));
  key("ArrowRight");
  expect(pdf.unmount).toHaveBeenCalled();
  await ready(); pdf.arrive(); await successor();
  // Closing the Stage stops one too.
  openStage(opener, [typed("report.pdf", "application/pdf")], 0);
  await vi.waitFor(() => expect(pdf.mounted).toBe(2));
  pdf.unmount.mockClear(); stage().close();
  expect(pdf.unmount).toHaveBeenCalled();

  // A clip that has not answered stops buffering.
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => {});
  openStage(opener, [typed("clip.webm", "video/webm"), item("shot.txt")], 0);
  const clip = await vi.waitFor(() => { const player = stage().querySelector("video")!; expect(player.getAttribute("src")).toBe("https://files.example/clip.webm"); return player; });
  key("ArrowRight");
  expect(clip.hasAttribute("src")).toBe(false);
  await ready(); await successor();
  stage().close();

  // A viewer that ignores the signal and draws late writes only to the well and the bar that left with it.
  let arrive!: () => void;
  registerStageViewer("late", async (viewport, _item, host) => {
    await new Promise<void>(resolve => { arrive = resolve; });
    viewport.replaceChildren("late pages"); host.tools.replaceChildren("late tools");
  });
  openStage(opener, [item("slow.bin", { kind: "late" }), item("shot.txt")], 0);
  await vi.waitFor(() => expect(arrive).toBeTypeOf("function"));
  key("ArrowRight"); await ready();
  arrive(); await successor();
});

it("plays a deck in order: each item's own title and caption, a progress rail, and a swipe on the bar; a fence item draws from its source and has no original", async () => {
  const { opener } = page();
  registerStageViewer("written", (viewport, item) => { viewport.textContent = `drawn from ${item.source}`; });
  openStage(opener, [
    item("before.png", { title: "The old header", caption: "It wrapped at 390 px." }),
    item("fence", { kind: "written", source: "flowchart LR", title: "How it merges" }),
    item("after.png", { caption: "One line now." }),
  ], 0, { deck: true });
  await ready();
  const steps = [...stage().querySelectorAll<HTMLButtonElement>(".stage-rail .stage-step")];
  const walked = () => steps.map(step => step.getAttribute("aria-current") ? "now" : step.hasAttribute("data-shown") ? "shown" : "ahead");
  expect(stage().querySelector(".stage-filmstrip")).toBeNull();
  expect(steps.map(step => step.getAttribute("aria-label"))).toEqual(["The old header, 1 of 3", "How it merges, 2 of 3", "after.png, 3 of 3"]);
  expect([text(".stage-title"), text(".stage-caption"), text(".stage-position"), walked()]).toEqual(["The old header", "It wrapped at 390 px.", "1 / 3", ["now", "ahead", "ahead"]]);
  const original = [...stage().querySelectorAll("button")].find(button => button.textContent === "Open original")!;
  expect(original.hidden).toBe(false);

  key("ArrowRight"); await ready();
  expect([text(".stage-title"), text(".stage-caption"), text(".stage-viewport"), walked()]).toEqual(["How it merges", "", "drawn from flowchart LR", ["shown", "now", "ahead"]]);
  expect(original.hidden).toBe(true);

  // A touch dragged left across the bar is the next item; the lift is not also a press on the step under it.
  const bar = stage().querySelector<HTMLElement>(".stage-deck")!;
  const touch = (type: string, x: number, target: Element = bar) => target.dispatchEvent(Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: 10 }), { pointerId: 7, pointerType: "touch" }));
  touch("pointerdown", 200, steps[0]); touch("pointerup", 120, steps[0]); steps[0]!.click();
  await ready();
  expect([text(".stage-title"), text(".stage-caption"), walked()]).toEqual(["after.png", "One line now.", ["shown", "shown", "now"]]);
  // → stops at the end; a step is still a way back.
  key("ArrowRight"); await ready();
  expect(text(".stage-position")).toBe("3 / 3");
  steps[0]!.click(); await ready();
  expect(text(".stage-title")).toBe("The old header");
});

it("is the only full-size viewer: the image dialog and the file dialog it replaced are gone", () => {
  for (const legacy of ["image-viewer.ts", "image-viewer.css", "reply-file-viewer.ts"]) expect(existsSync(new URL(legacy, import.meta.url)), legacy).toBe(false);
});
