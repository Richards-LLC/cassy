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
    JSON.stringify({ ...sample, labels: Array.from({ length: 25 }, (_, i) => `Day ${i}`) }),
    JSON.stringify({ ...sample, series: [{ name: "Mismatch", values: [1] }] }),
    JSON.stringify({ ...sample, series: [{ name: "Too large", values: [1e13, 1, 2] }] }),
    JSON.stringify({ ...sample, series: [sample.series[0], sample.series[0]] }),
    JSON.stringify({ ...sample, labels: ["Mon", "Mon", "Wed"] }),
    JSON.stringify({ ...sample, series: Array.from({ length: 3 }, (_, i) => ({ name: `Series ${i}`, values: [1, 2, 3] })) }),
    JSON.stringify({ ...sample, title: "x".repeat(16_385) }),
  ];
  const root = document.createElement("div");
  root.append(...renderMarkdown(document, cases.map(fence).join("\n\n")));
  await vi.waitFor(() => expect(root.querySelectorAll('[data-rich-state="fallback"]')).toHaveLength(cases.length));
  expect([...root.querySelectorAll("pre")].map(pre => pre.textContent)).toEqual(cases);
  expect([...root.querySelectorAll("pre")].every(pre => !pre.hidden)).toBe(true);
  expect(root.querySelector("svg")).toBeNull();
});
