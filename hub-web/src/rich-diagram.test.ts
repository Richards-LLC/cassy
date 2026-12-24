// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { renderMarkdown } from "./markdown-renderer";

let root: HTMLElement;
beforeEach(() => {
  // jsdom has no canvas font metrics; the browser journey proves real layout.
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  root = document.createElement("div"); document.body.append(root);
});
afterEach(() => { vi.restoreAllMocks(); root.remove(); });

/** The real Markdown path, with the SVG laid out at `width` pixels and its own proportions. */
async function mounted(source: string, width?: number) {
  root.append(...renderMarkdown(document, `\`\`\`mermaid\n${source}\n\`\`\``));
  await vi.waitFor(() => expect(root.querySelector('figure[data-stage-kind="diagram"] svg')).not.toBeNull());
  const figure = root.querySelector<HTMLElement>("figure")!, svg = figure.querySelector("svg")!;
  const [, , wide, tall] = svg.getAttribute("viewBox")!.split(" ").map(Number);
  const shown = width ?? wide!;
  svg.getBoundingClientRect = () => ({ left: 0, top: 0, right: shown, bottom: shown * tall! / wide!, width: shown, height: shown * tall! / wide!, x: 0, y: 0, toJSON: () => ({}) });
  return { figure, svg, wide: wide!, tall: tall!, view: () => svg.getAttribute("viewBox")!.split(" ").map(Number) };
}
/** jsdom has no PointerEvent: a MouseEvent carrying the pointer field the gesture reads. */
const pointer = (target: Element, type: string, pointerId: number, clientX: number, clientY: number) =>
  target.dispatchEvent(Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }), { pointerId }));
const wheel = (target: Element, init: WheelEventInit) => {
  const event = new WheelEvent("wheel", { bubbles: true, cancelable: true, clientX: 0, clientY: 0, ...init });
  target.dispatchEvent(event);
  return event.defaultPrevented;
};

it("zooms from the buttons, the wheel and a pinch, pans by dragging, and fits again", async () => {
  const { figure, svg, wide, tall, view } = await mounted("flowchart LR\nA[Build] --> B[Inspect]\nB --> C[Ship]");
  const fit = svg.getAttribute("viewBox");
  const press = (name: string) => figure.querySelector<HTMLButtonElement>(`.diagram-controls [aria-label="${name}"]`)!.click();

  // A button zooms about the middle: two thirds of the diagram, still centred.
  press("Zoom in");
  expect(view()[2]).toBeCloseTo(wide / 1.5, 1);
  expect(view()[0]! + view()[2]! / 2).toBeCloseTo(wide / 2, 1);
  expect(figure.hasAttribute("data-zoomed")).toBe(true);

  // A drag moves the diagram with the pointer, stops at its edge, and is not also a click on what it started over.
  const clicks = vi.fn(); figure.addEventListener("click", clicks);
  const label = svg.querySelector("text")!, before = view()[0]!;
  pointer(label, "pointerdown", 1, 100, 20); pointer(label, "pointermove", 1, 85, 20);
  expect(view()[0]).toBeCloseTo(before + 15 / 1.5, 1);
  pointer(label, "pointermove", 1, 100_000, 20); pointer(label, "pointerup", 1, 100_000, 20);
  expect(view()[0]).toBe(0);
  label.dispatchEvent(new MouseEvent("click", { bubbles: true })); expect(clicks).not.toHaveBeenCalled();
  label.dispatchEvent(new MouseEvent("click", { bubbles: true })); expect(clicks).toHaveBeenCalledTimes(1);

  // The wheel belongs to the thread until the diagram is in use; then it zooms about the pointer.
  expect(wheel(svg, { deltaY: -100 })).toBe(false);
  expect(view()[2]).toBeCloseTo(wide / 1.5, 1);
  expect(wheel(svg, { deltaY: -100, ctrlKey: true })).toBe(true);
  expect(view()[2]).toBeCloseTo(wide / 1.5 / Math.E, 1);
  expect(view()[0]).toBe(0);
  figure.focus();
  expect(wheel(svg, { deltaY: 100 })).toBe(true);
  expect(view()[2]).toBeGreaterThan(wide / 1.5 / Math.E);

  // Two fingers moving apart to twice their distance double the scale.
  const pinched = view()[2]!;
  pointer(svg, "pointerdown", 1, 40, 20); pointer(svg, "pointerdown", 2, 60, 20);
  pointer(svg, "pointermove", 2, 80, 20);
  expect(view()[2]).toBeCloseTo(pinched / 2, 1);
  pointer(svg, "pointerup", 1, 40, 20); pointer(svg, "pointerup", 2, 80, 20);

  // Zooming stops at eight times the fit, and the view keeps the diagram's proportions throughout.
  for (let count = 0; count < 12; count++) press("Zoom in");
  expect(view()[2]).toBeCloseTo(wide / 8, 1);
  expect(view()[2]! / view()[3]!).toBeCloseTo(wide / tall, 1);

  press("Fit diagram");
  expect(svg.getAttribute("viewBox")).toBe(fit);
  expect(figure.hasAttribute("data-zoomed")).toBe(false);
  // At fit a turn of the wheel that cannot zoom out is the thread's again.
  expect(wheel(svg, { deltaY: 100 })).toBe(false);
});

it("draws a flowchart past the old 200-edge cap and zooms it to a readable size", async () => {
  const { figure, wide, view } = await mounted(["flowchart LR", ...Array.from({ length: 250 }, (_, node) => `N${node} --> N${node + 1}`)].join("\n"), 600);
  expect(figure.querySelectorAll(".pele-edge")).toHaveLength(250);
  // Fitted to 600 pixels, the chain is drawn far below reading size; the zoom reaches four pixels to a diagram unit.
  for (let count = 0; count < 30; count++) figure.querySelector<HTMLButtonElement>('[aria-label="Zoom in"]')!.click();
  expect(wide / 600).toBeGreaterThan(8);
  expect(view()[2]).toBeCloseTo(600 / 4, 1);
});
