// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mountPdfViewer } from "./rich-pdf";

const WIDTH = 600, HEIGHT = 800;
const pdf = vi.hoisted(() => ({ total: 1000, read: [] as number[], destroy: vi.fn(async () => undefined), cleanup: vi.fn() }));
/** Page 3 splits "needle" over two text runs; page 700 holds it twice. */
const lines = (number: number) => number === 3 ? ["a nee", "dle here"] : number === 700 ? ["Needle and needle"] : [`plain ${number}`];

vi.mock("pdfjs-dist", () => ({
  GlobalWorkerOptions: {},
  TextLayer: class {
    static cleanup() {}
    textDivs: HTMLElement[] = []; textContentItemsStr: string[] = [];
    constructor(private options: { textContentSource: { items: { str: string }[] }; container: HTMLElement }) {}
    async render() {
      for (const { str } of this.options.textContentSource.items) {
        const span = document.createElement("span"); span.textContent = str;
        this.textDivs.push(span); this.textContentItemsStr.push(str); this.options.container.append(span);
      }
    }
  },
  getDocument: () => ({
    destroy: pdf.destroy,
    promise: Promise.resolve({
      numPages: pdf.total,
      getPage: async (number: number) => {
        pdf.read.push(number);
        return {
          userUnit: 1, cleanup: pdf.cleanup,
          getViewport: ({ scale }: { scale: number }) => ({ width: WIDTH * scale, height: HEIGHT * scale }),
          render: () => ({ promise: Promise.resolve(), cancel() {} }),
          getTextContent: async () => ({ items: lines(number).map(str => ({ str, hasEOL: false })) }),
        };
      },
    }),
  }),
}));

let observers: { root: HTMLElement; report: (page: number, isIntersecting: boolean) => void; live: boolean }[];
let viewport: HTMLElement;
beforeEach(() => {
  observers = []; pdf.total = 1000; pdf.read = []; pdf.destroy.mockClear(); pdf.cleanup.mockClear();
  vi.stubGlobal("fetch", vi.fn(async () => new Response("%PDF-1.7")));
  vi.stubGlobal("devicePixelRatio", 2);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("IntersectionObserver", class {
    entry; targets = new Map<string, Element>();
    constructor(callback: (entries: unknown[]) => void, { root }: { root: HTMLElement }) {
      this.entry = { root, live: true, report: (page: number, isIntersecting: boolean) => callback([{ target: this.targets.get(String(page)), isIntersecting }]) };
      observers.push(this.entry);
    }
    observe(target: HTMLElement) { this.targets.set(target.dataset.page!, target); }
    disconnect() { this.entry.live = false; }
  });
  // jsdom has no layout: 600px of room, and pages stacked by their styled height.
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(800);
  vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(10_000_000);
  vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (this: HTMLElement) { return (Number(this.dataset.page) - 1) * parseFloat(this.style.height); });
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AA");
  viewport = document.createElement("div"); document.body.append(viewport);
});
afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

const page = (number: number) => viewport.querySelector<HTMLElement>(`.pdf-page[data-page="${number}"]`)!;
const press = (label: string) => viewport.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click();
const open = async (density: "card" | "stage") => {
  const viewer = mountPdfViewer(viewport, { url: "https://machine.test/content", name: "Report.pdf" }, { density });
  await viewer.ready;
  return viewer;
};
const near = async (number: number) => {
  observers.find(({ root }) => root.className === "pdf-scroll")!.report(number, true);
  await vi.waitFor(() => expect(page(number).querySelector(".pdf-text")).not.toBeNull());
};

it("draws a card's first page at device pixels, counts every page, and keeps no document open", async () => {
  const viewer = await open("card");
  const image = viewport.querySelector("img")!;
  expect([image.width, image.height]).toEqual([1200, 1600]);
  expect(viewport.querySelector("canvas")).toBeNull();
  expect(viewport.textContent).toBe("page 1 / 1000");
  expect(pdf.read).toEqual([1]);
  expect(pdf.destroy).toHaveBeenCalledOnce();
  viewer.unmount();
  expect(viewport.childElementCount).toBe(0);
});

it("reaches the last of a thousand pages while holding pixels only for pages near the reader, and frees all of it on unmount", async () => {
  const viewer = await open("stage");
  expect(viewport.querySelectorAll(".pdf-page")).toHaveLength(1000);
  expect(pdf.read).toEqual([1]);
  await near(1);
  const first = page(1).querySelector("canvas")!;
  expect(first.width).toBe(1200);
  press("Go to page 1000");
  expect(viewport.textContent).toContain("page 1000 / 1000");
  observers[0]!.report(1, false);
  await near(1000);
  expect(first.width).toBe(0);
  expect(viewport.querySelectorAll(".pdf-page canvas")).toHaveLength(1);
  expect(page(1).childElementCount).toBe(0);
  await vi.waitFor(() => expect(pdf.cleanup).toHaveBeenCalledOnce());
  const last = page(1000).querySelector("canvas")!;
  expect(last.getAttribute("aria-label")).toBe("Report.pdf · Page 1000 of 1000");
  viewer.unmount();
  expect(last.width).toBe(0);
  expect(observers.map(({ live }) => live)).toEqual([false, false]);
  expect(pdf.destroy).toHaveBeenCalledOnce();
  expect(viewport.childElementCount).toBe(0);
});

it("finds text on pages not drawn yet, across text runs, and steps through matches both ways", async () => {
  await open("stage");
  const field = viewport.querySelector<HTMLInputElement>("input[type=search]")!;
  const tally = viewport.querySelector("output")!;
  field.value = "NEEDLE"; field.dispatchEvent(new Event("input"));
  await vi.waitFor(() => expect(tally.textContent).toBe("1 / 3"), { timeout: 10_000 });
  expect(viewport.textContent).toContain("page 3 / 1000");
  await near(3);
  await vi.waitFor(() => expect([...page(3).querySelectorAll("mark[data-active]")].map(hit => hit.textContent)).toEqual(["nee", "dle"]));
  press("Previous match");
  expect(tally.textContent).toBe("3 / 3");
  expect(viewport.textContent).toContain("page 700 / 1000");
  await near(700);
  await vi.waitFor(() => expect([...page(700).querySelectorAll("mark")].map(hit => [hit.textContent, "active" in hit.dataset])).toEqual([["Needle", false], ["needle", true]]));
  press("Next match");
  expect(tally.textContent).toBe("1 / 3");
  field.value = "absent"; field.dispatchEvent(new Event("input"));
  await vi.waitFor(() => expect(tally.textContent).toBe("No matches"), { timeout: 10_000 });
  expect(viewport.querySelector("mark")).toBeNull();
});

it("zooms from fit width to actual size and back, and redraws the visible page at the new device pixels", async () => {
  await open("stage"); await near(1);
  const state = () => ["Fit width", "Actual size, 1:1"].map(label => viewport.querySelector(`button[aria-label="${label}"]`)!.getAttribute("aria-pressed"));
  expect([page(1).style.width, ...state()]).toEqual(["600px", "true", "false"]);
  press("Actual size, 1:1");
  expect([page(1).style.width, page(1000).style.width, ...state()]).toEqual(["800px", "800px", "false", "true"]);
  await vi.waitFor(() => expect(page(1).querySelector("canvas")!.width).toBe(1600));
  press("Zoom in");
  expect([page(1).style.width, ...state()]).toEqual(["1000px", "false", "false"]);
  expect(viewport.querySelector(".pdf-percent")!.textContent).toBe("125%");
  press("Fit width");
  expect([page(1).style.width, ...state()]).toEqual(["600px", "true", "false"]);
});
