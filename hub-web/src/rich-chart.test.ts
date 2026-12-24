// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { renderMarkdown } from "./markdown-renderer";

const sample = {
  kind: "line", title: "CI duration fell this week", xLabel: "Day", yLabel: "Minutes",
  labels: ["Mon", "Tue", "Wed"],
  series: [{ name: "Build", values: [4, 0, -2] }, { name: "Tests", values: [3, 1, 2] }],
};
const fence = (source: string) => `\`\`\`chart\n${source}\n\`\`\``;

it("enhances line and bar fences without losing exact values, labels or literal source", async () => {
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, ["line", "bar"].map(kind => fence(JSON.stringify({ ...sample, kind }))).join("\n\n")));
  await vi.waitFor(() => expect(root.querySelectorAll("svg[role=img]")).toHaveLength(2));
  const figures = root.querySelectorAll("figure");
  for (const figure of figures) {
    expect(figure.querySelector("svg")?.getAttribute("aria-label")).toContain(sample.title);
    expect(figure.querySelector("svg")?.textContent).toContain("Minutes");
    expect(figure.querySelector("svg")?.textContent).toContain("Day");
    expect(figure.querySelector(".chart-legend")?.textContent).toContain("Build");
    expect(figure.querySelector(".chart-legend")?.textContent).toContain("Tests");
    expect([...figure.querySelectorAll("tbody tr")].map(row => [...row.children].map(cell => cell.textContent)))
      .toEqual([["Mon", "4", "3"], ["Tue", "0", "1"], ["Wed", "-2", "2"]]);
    expect(figure.querySelectorAll("[points], [cx], [x]").length).toBeGreaterThan(0);
    expect(figure.querySelector("svg")?.outerHTML).not.toMatch(/NaN|Infinity/);
  }
  expect(figures[0]!.querySelectorAll("polyline")).toHaveLength(2);
  expect(figures[1]!.querySelectorAll(".chart-bar")).toHaveLength(6);
  const pre = root.querySelector("pre")!;
  expect(pre.hidden).toBe(true);
  root.querySelector<HTMLButtonElement>('[data-action="source"]')!.click();
  expect(pre.hidden).toBe(false);
  expect(pre.textContent).toBe(JSON.stringify(sample));
});

it("keeps malformed, unsupported and oversized chart fences as selectable source", async () => {
  const cases = [
    "{broken", "kind,x,y\nline,Mon,4", "null",
    JSON.stringify({ ...sample, kind: "pie" }),
    JSON.stringify({ ...sample, kind: ["line"] }),
    JSON.stringify({ ...sample, labels: Array.from({ length: 257 }, (_, i) => `Day ${i}`), series: [{ name: "Build", values: Array.from({ length: 257 }, () => 1) }] }),
    JSON.stringify({ ...sample, series: [{ name: "Mismatch", values: [1] }] }),
    JSON.stringify({ ...sample, series: [{ name: "Too large", values: [1e13, 1, 2] }] }),
    JSON.stringify({ ...sample, series: [sample.series[0], sample.series[0]] }),
    JSON.stringify({ ...sample, labels: ["Mon", "Mon", "Wed"] }),
    JSON.stringify({ ...sample, series: Array.from({ length: 9 }, (_, i) => ({ name: `Series ${i}`, values: [1, 2, 3] })) }),
    JSON.stringify({ ...sample, kind: "stacked" }),
    JSON.stringify({ ...sample, kind: "donut" }),
    JSON.stringify({ ...sample, kind: "donut", series: [{ name: "Nothing", values: [0, 0, 0] }] }),
    JSON.stringify({ ...sample, kind: "scatter" }),
    JSON.stringify({ ...sample, kind: "scatter", series: [{ name: "Build", points: [[1, 2], [3]] }] }),
    JSON.stringify({ ...sample, title: "x".repeat(16_385) }),
  ];
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, cases.map(fence).join("\n\n")));
  await vi.waitFor(() => expect(root.querySelectorAll('[data-rich-state="fallback"]')).toHaveLength(cases.length));
  expect([...root.querySelectorAll("pre")].map(pre => pre.textContent)).toEqual(cases);
  expect([...root.querySelectorAll("pre")].every(pre => !pre.hidden)).toBe(true);
  expect(root.querySelector("svg")).toBeNull();
});

const lanes = (kind: string) => ({
  kind, title: "Eight lanes over 128 runs", xLabel: "Run", yLabel: "Minutes",
  labels: Array.from({ length: 128 }, (_, run) => `r${run}`),
  series: Array.from({ length: 8 }, (_, lane) => ({ name: `Lane ${lane}`, values: Array.from({ length: 128 }, (_, run) => (lane + 1) * (run % 7)) })),
});
const stages = {
  kind: "donut", title: "Where a CI run spends its time", xLabel: "Stage", yLabel: "Minutes",
  labels: ["Clone", "Deps", "Build", "Lint", "Unit", "Journeys", "Package", "Publish"],
  series: [{ name: "Monday", values: [1, 2, 3, 4, 5, 6, 7, 8] }],
};
const spread = {
  kind: "scatter", title: "Bigger diffs take longer", xLabel: "Lines changed", yLabel: "Minutes",
  series: Array.from({ length: 8 }, (_, lane) => ({ name: `Lane ${lane}`, points: Array.from({ length: 128 }, (_, run) => [run * 10, lane + run / 4]) })),
};
async function figuresFor(charts: object[]): Promise<HTMLElement[]> {
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, charts.map(item => fence(JSON.stringify(item))).join("\n\n")));
  await vi.waitFor(() => expect(root.querySelectorAll('figure[data-stage-kind="chart"]')).toHaveLength(charts.length));
  return [...root.querySelectorAll<HTMLElement>("figure")];
}
/** jsdom has no PointerEvent: a MouseEvent carrying the pointer field the chart reads. */
const pointer = (target: Element, type: string, clientX = 0, clientY = 0) =>
  target.dispatchEvent(Object.assign(new MouseEvent(type, { bubbles: true, clientX, clientY }), { pointerType: "mouse" }));

it("draws area, stacked, scatter, donut and sparkline at eight series and 128 points", async () => {
  const [area, stacked, sparkline, scatter, donut] = await figuresFor([lanes("area"), lanes("stacked"), lanes("sparkline"), spread, stages]);
  expect(area!.querySelectorAll(".chart-area")).toHaveLength(8);
  expect(area!.querySelectorAll("polyline")).toHaveLength(8);
  expect(stacked!.querySelectorAll(".chart-bar")).toHaveLength(8 * 128);
  expect(sparkline!.querySelectorAll("polyline")).toHaveLength(8);
  expect(scatter!.querySelectorAll(".chart-series > :is(circle, rect, polygon)")).toHaveLength(8 * 128);
  expect(scatter!.querySelectorAll(".chart-hollow")).toHaveLength(4 * 128);
  expect(donut!.querySelectorAll(".chart-slice")).toHaveLength(8);
  for (const figure of [area, stacked, sparkline, scatter, donut]) expect(figure!.querySelector("svg")!.outerHTML).not.toMatch(/NaN|Infinity/);
  // Each stack ends at its total on a round axis: run 6 sums 6 × (1 + … + 8) = 216, the tallest, on a 0–250 axis
  // drawn from y 276 up to y 28.
  expect([...stacked!.querySelectorAll("svg > .chart-figure")].map(tick => tick.textContent)).toEqual(["0", "50", "100", "150", "200", "250"]);
  expect(Math.min(...[...stacked!.querySelectorAll(".chart-bar")].map(bar => Number(bar.getAttribute("y"))))).toBeCloseTo(276 - 216 / 250 * 248, 1);
  // The slices share one ring in proportion: Publish is 8 of 36.
  const [dash, around] = donut!.querySelectorAll(".chart-slice")[7]!.getAttribute("stroke-dasharray")!.split(" ").map(Number);
  expect((dash! + 1) / around!).toBeCloseTo(8 / 36, 3);
  expect(donut!.querySelector(".chart-legend")?.textContent).toContain("8th: Publish");
  // Clone is 1 of 36, too thin to hold its number; the other seven carry theirs.
  expect([...donut!.querySelectorAll(".chart-number")].map(number => number.textContent)).toEqual(["2", "3", "4", "5", "6", "7", "8"]);
  expect([...scatter!.querySelectorAll("thead th")].map(cell => cell.textContent)).toEqual(["Series", "Lines changed", "Minutes"]);
  expect(scatter!.querySelectorAll("tbody tr")).toHaveLength(8 * 128);
  expect([...scatter!.querySelectorAll("tbody tr")].at(-1)!.textContent).toBe("Lane 7127038.75");
  expect(stacked!.querySelectorAll("tbody tr")).toHaveLength(128);
});

it("reads out every series at the pointer and at the arrow keys, and a slice's share", async () => {
  const [line, donut] = await figuresFor([lanes("line"), stages]);
  const svg = line!.querySelector("svg")!, readout = line!.querySelector("output")!;
  const reading = (run: number) => [`r${run}`, ...Array.from({ length: 8 }, (_, lane) => `Lane ${lane} ${(lane + 1) * (run % 7)}`)].join(" · ");
  // jsdom lays nothing out, so the pointer is read in the chart's own 640-wide drawing: run 3 sits at x ≈ 72.
  pointer(svg, "pointermove", 72, 150);
  expect(readout.textContent).toBe(reading(3));
  expect(svg.querySelector(".chart-cursor")?.getAttribute("x1")).toBe("71.64");
  svg.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight" }));
  expect(readout.textContent).toBe(reading(4));
  svg.dispatchEvent(new KeyboardEvent("keydown", { key: "End" }));
  svg.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight" }));
  expect(readout.textContent).toBe(reading(127));
  pointer(svg, "pointerleave");
  expect(readout.textContent).toBe("");
  expect(svg.querySelector(".chart-cursor")).toBeNull();
  pointer(donut!.querySelectorAll(".chart-slice")[2]!, "pointermove");
  expect(donut!.querySelector("output")!.textContent).toBe("Build · 3 · 8.33%");
});

it("redraws in CSS pixels at the width the figure is given", async () => {
  const observed = new Map<Element, (entries: Array<{ contentRect: { width: number } }>) => void>();
  vi.stubGlobal("ResizeObserver", class {
    constructor(private readonly callback: (entries: Array<{ contentRect: { width: number } }>) => void) {}
    observe(target: Element): void { observed.set(target, this.callback); }
  });
  try {
    const [figure] = await figuresFor([sample]);
    const svg = figure!.querySelector("svg")!;
    const offer = (width: number) => observed.get(figure!)!([{ contentRect: { width } }]);
    offer(350);
    expect(svg.getAttribute("viewBox")).toBe("0 0 350 200");
    offer(1180);
    expect(svg.getAttribute("viewBox")).toBe("0 0 1180 420");
    expect(svg.querySelectorAll("polyline")).toHaveLength(2);
    // Hidden behind Source it reports no width, and keeps the drawing it had.
    offer(0);
    expect(svg.getAttribute("viewBox")).toBe("0 0 1180 420");
  } finally { vi.unstubAllGlobals(); }
});
