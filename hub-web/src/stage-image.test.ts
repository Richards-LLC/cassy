// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { openStage, type StageItem } from "./stage";

// jsdom has no modal dialog: the stubs open and close it and fire `close` as a browser does.
beforeAll(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  HTMLDialogElement.prototype.close = function () { if (!this.open) return; this.open = false; this.dispatchEvent(new Event("close")); };
});
afterEach(() => { document.querySelector<HTMLDialogElement>("dialog.stage")?.close(); document.body.replaceChildren(); vi.restoreAllMocks(); });

function picture(name: string): StageItem {
  return { file: { artifact_id: name, name, mime: "image/png", size_bytes: 1, sha256: "" }, fetchView: async () => ({ ok: true, view: { artifact_id: name, url: `https://files.example/${name}` } }) };
}
function open(items: StageItem[]) {
  const opener = document.createElement("button"); document.body.append(opener);
  openStage(opener, items, 0);
  return document.querySelector<HTMLDialogElement>("dialog.stage")!;
}
const rect = (left: number, top: number, width: number, height: number) => new DOMRect(left, top, width, height);
const key = (dialog: HTMLElement, name: string, shiftKey = false) => dialog.dispatchEvent(new KeyboardEvent("keydown", { key: name, shiftKey, bubbles: true, cancelable: true }));

it("inspects one picture: zoom to 8×, pan, pinch, 1:1, fit width and a loupe, and a swipe at fit walks the turn", async () => {
  const dialog = open([picture("First.png"), picture("Second.png")]);
  const canvas = await vi.waitFor(() => { const node = dialog.querySelector<HTMLElement>(".stage-canvas"); expect(node).not.toBeNull(); return node!; });
  const image = canvas.querySelector<HTMLImageElement>(":scope > img")!;
  const control = (name: string) => [...dialog.querySelectorAll<HTMLButtonElement>(".stage-zoom button")].find(button => (button.getAttribute("aria-label") ?? button.textContent) === name)!;
  const zoom = () => dialog.querySelector(".stage-zoom-value")!.textContent;
  // A 400×200 well; the picture is 800 pixels wide and laid out at 200×200 in the middle of it.
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(rect(0, 0, 400, 200));
  vi.spyOn(image, "getBoundingClientRect").mockReturnValue(rect(100, 0, 200, 200));
  Object.defineProperties(image, { naturalWidth: { value: 800 }, clientWidth: { value: 200 }, clientHeight: { value: 200 } });
  expect(image.alt).toBe("First.png");
  // Nothing answers before the picture has arrived.
  expect(control("Zoom in").disabled).toBe(true);
  await vi.waitFor(() => expect(image.getAttribute("src")).toBe("https://files.example/First.png"));
  image.dispatchEvent(new Event("load"));
  await vi.waitFor(() => expect(dialog.dataset.state).toBe("ready"));
  expect(zoom()).toBe("Fit");
  expect(control("Zoom out").disabled).toBe(true);

  key(dialog, "+");
  expect(image.style.transform).toBe("translate(0px, 0px) scale(1.5)");
  expect(zoom()).toBe("1.5×");
  for (let press = 0; press < 20; press++) control("Zoom in").click();
  expect(zoom()).toBe("8.0×");
  expect(control("Zoom in").disabled).toBe(true);
  // Pan stops at the picture's edge: 8 × 200 across a 400 well leaves 600 either side.
  for (let press = 0; press < 20; press++) key(dialog, "ArrowRight", true);
  expect(image.style.transform).toBe("translate(-600px, 0px) scale(8)");
  expect(dialog.querySelector(".stage-title")!.textContent).toBe("First.png");
  key(dialog, "0");
  expect(image.style.transform).toBe("translate(0px, 0px) scale(1)");

  // 1:1 shows one image pixel per screen pixel: 800 wide, drawn 200 wide at fit.
  control("1:1, actual size").click();
  expect(zoom()).toBe("4.0×");
  // Fit width fills the 400 well and starts a tall picture at its top.
  control("Fit width").click();
  expect(image.style.transform).toBe("translate(0px, 100px) scale(2)");
  control("Fit image").click();

  const pointer = (type: string, id: number, x: number, pointerType = "touch", y = 100) =>
    canvas.dispatchEvent(Object.assign(new Event(type, { bubbles: true, cancelable: true }), { pointerId: id, pointerType, button: 0, clientX: x, clientY: y }));
  // Two fingers moving apart to twice the distance double the zoom.
  pointer("pointerdown", 1, 100); pointer("pointerdown", 2, 200); pointer("pointermove", 2, 300);
  expect(zoom()).toBe("2.0×");
  pointer("pointerup", 1, 100); pointer("pointerup", 2, 300);
  control("Fit image").click();

  // The loupe follows the pointer over the picture at twice the size, and hides off it.
  const lens = dialog.querySelector<HTMLElement>(".stage-loupe")!, magnified = lens.querySelector("img")!;
  Object.defineProperty(lens, "offsetWidth", { value: 100 });
  pointer("pointermove", 9, 150, "mouse", 50);
  expect(lens.hidden).toBe(true);
  control("Loupe").click();
  expect(control("Loupe").getAttribute("aria-pressed")).toBe("true");
  expect(lens.hidden).toBe(false);
  expect(magnified.getAttribute("src")).toBe("https://files.example/First.png");
  expect(magnified.style.width).toBe("400px");
  // The point under the pointer, 50px into the picture each way, sits at the lens centre.
  expect(lens.style.transform).toBe("translate(100px, 0px)");
  expect(magnified.style.transform).toBe("translate(-50px, -50px)");
  pointer("pointermove", 9, 20, "mouse", 50);
  expect(lens.hidden).toBe(true);
  control("Loupe").click();

  // At fit, a sideways touch walks to the next item; a mostly vertical one does not.
  pointer("pointerdown", 3, 300, "touch", 100); pointer("pointerup", 3, 240, "touch", 190);
  expect(dialog.querySelector(".stage-position")!.textContent).toBe("1 / 2");
  pointer("pointerdown", 4, 300); pointer("pointerup", 4, 200);
  await vi.waitFor(() => expect(dialog.querySelector(".stage-title")!.textContent).toBe("Second.png"));
  expect(dialog.querySelector(".stage-position")!.textContent).toBe("2 / 2");
});

it("shows a Before and After pair as one item with all four ways to compare, and fails as one when a side is refused", async () => {
  const pair: StageItem = { ...picture("After.png"), before: picture("Before.png") };
  const dialog = open([pair, { ...picture("Kept.png"), before: { ...picture("Gone.png"), fetchView: async () => ({ ok: false, status: 404 }) } }]);
  const compare = await vi.waitFor(() => { const node = dialog.querySelector<HTMLElement>(".stage-viewport .image-compare"); expect(node).not.toBeNull(); return node!; });
  expect(dialog.querySelector(".stage-title")!.textContent).toBe("Before.png / After.png");
  expect(dialog.querySelectorAll(".stage-tile")).toHaveLength(2);
  const sides = [...compare.querySelectorAll<HTMLImageElement>(".image-compare-pane img")];
  expect(sides.map(image => image.alt)).toEqual(["Before.png", "After.png"]);
  await vi.waitFor(() => expect(sides.map(image => image.getAttribute("src"))).toEqual(["https://files.example/Before.png", "https://files.example/After.png"]));
  for (const image of sides) image.dispatchEvent(new Event("load"));
  await vi.waitFor(() => expect(dialog.dataset.state).toBe("ready"));
  expect(compare.dataset.layout).toBe("swipe");
  expect([...compare.querySelectorAll(".image-compare-modes button")].map(button => button.textContent)).toEqual(["2-up", "Onion skin", "Difference"]);
  // The divider keeps its own arrow keys; they do not walk the turn.
  const slider = compare.querySelector<HTMLInputElement>(".image-compare-slider")!;
  slider.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }));
  expect(dialog.querySelector(".stage-position")!.textContent).toBe("1 / 2");

  dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }));
  await vi.waitFor(() => expect(dialog.dataset.state).toBe("failed"));
  expect(dialog.querySelector(".stage-status")!.textContent).toBe("Couldn't load Gone.png / Kept.png. Try again or choose another item.");
  expect(dialog.querySelector(".stage-viewport")!.childElementCount).toBe(0);
});
