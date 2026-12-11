import "./rich-chart.css";

interface Chart {
  kind: "line" | "bar";
  title: string;
  xLabel: string;
  yLabel: string;
  labels: string[];
  series: Array<{ name: string; values: number[] }>;
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function label(value: unknown, limit: number): value is string {
  return typeof value === "string" && value.trim().length > 0 && value.length <= limit && !/[\u0000-\u001f\u007f]/.test(value);
}

/** A small JSON-only dialect: bounded before parsing and before drawing. */
function parseChart(source: string): Chart {
  if (source.length > 16_384 || new TextEncoder().encode(source).length > 16_384) throw new Error("Chart source exceeds 16 KiB");
  const data: unknown = JSON.parse(source);
  if (!record(data) || (data.kind !== "line" && data.kind !== "bar") ||
      !label(data.title, 160) || !label(data.xLabel, 24) || !label(data.yLabel, 24) ||
      !Array.isArray(data.labels) || data.labels.length < 1 || data.labels.length > 24 ||
      !data.labels.every(item => label(item, 80)) || new Set(data.labels).size !== data.labels.length ||
      !Array.isArray(data.series) || data.series.length < 1 || data.series.length > 2) throw new Error("Invalid chart");
  const names = new Set<string>();
  for (const series of data.series) {
    if (!record(series) || !label(series.name, 80) || names.has(series.name) ||
        !Array.isArray(series.values) || series.values.length !== data.labels.length ||
        !series.values.every(value => typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= 1e12)) throw new Error("Invalid chart series");
    names.add(series.name);
  }
  return data as unknown as Chart;
}

const NS = "http://www.w3.org/2000/svg";

/** All source strings enter text nodes; there is no SVG/HTML source injection. */
export function chart(document: Document, source: string): HTMLElement {
  const data = parseChart(source);
  const figure = document.createElement("figure");
  figure.className = "rich-chart";
  const caption = document.createElement("figcaption");
  caption.textContent = data.title;
  figure.append(caption);
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 320 250");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", `${data.title}. ${data.kind === "line" ? "Line" : "Bar"} chart. ${data.xLabel}; ${data.yLabel}. Exact values in the data table.`);
  const element = (tag: string, attrs: Record<string, string | number>, text?: string, parent: Element = svg): SVGElement => {
    const node = document.createElementNS(NS, tag);
    for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, String(value));
    if (text !== undefined) node.textContent = text;
    parent.append(node);
    return node;
  };
  element("title", {}, data.title);
  element("desc", {}, `${data.yLabel} by ${data.xLabel}. Series: ${data.series.map(series => series.name).join(", ")}. Open Data table for every value.`);
  const values = data.series.flatMap(series => series.values);
  const low = Math.min(0, ...values);
  const high = Math.max(0, ...values);
  const range = high - low || 1;
  const left = 64, right = 304, top = 32, bottom = 194;
  const y = (value: number): number => bottom - (value - low) / range * (bottom - top);
  const step = (right - left) / data.labels.length;
  const x = (index: number): number => left + step * (index + 0.5);
  const tick = (value: number): string => {
    if (value === 0) return "0";
    return Math.abs(value) >= 1e5 || Math.abs(value) < 0.01
      ? value.toExponential(1) : new Intl.NumberFormat("en", { maximumSignificantDigits: 3 }).format(value);
  };
  for (let index = 0; index <= 4; index++) {
    const value = low + range * index / 4;
    element("line", { x1: left, x2: right, y1: y(value), y2: y(value), class: "chart-grid" });
    element("text", { x: left - 6, y: y(value) + 4, "text-anchor": "end" }, tick(value));
  }
  element("line", { x1: left, x2: right, y1: y(0), y2: y(0), class: "chart-axis" });
  element("text", { x: left, y: 14 }, data.yLabel);
  element("text", { x: (left + right) / 2, y: 242, "text-anchor": "middle" }, data.xLabel);
  const tickCount = Math.min(4, data.labels.length);
  const ticks = new Set(Array.from({ length: tickCount }, (_, index) =>
    tickCount === 1 ? 0 : Math.round(index * (data.labels.length - 1) / (tickCount - 1))));
  for (const index of ticks) {
    const text = data.labels[index]!;
    const node = element("text", { x: x(index), y: 214, "text-anchor": "middle" }, text.length > 8 ? `${text.slice(0, 7)}…` : text);
    element("title", {}, text, node);
  }
  data.series.forEach((series, seriesIndex) => {
    const group = element("g", { class: `chart-series chart-series-${seriesIndex}` });
    element("title", {}, series.name, group);
    if (data.kind === "line") {
      element("polyline", { points: series.values.map((value, index) => `${x(index)},${y(value)}`).join(" "), class: "chart-line", "stroke-dasharray": seriesIndex ? "5 3" : "none" }, undefined, group);
    }
    series.values.forEach((value, index) => {
      const px = x(index), py = y(value);
      const mark = data.kind === "bar"
        ? element("rect", { x: left + step * index + step * 0.1 + seriesIndex * step * 0.8 / data.series.length, y: Math.min(py, y(0)), width: step * 0.8 / data.series.length, height: Math.abs(y(0) - py), class: "chart-bar" }, undefined, group)
        : seriesIndex === 0
          ? element("circle", { cx: px, cy: py, r: 2.5 }, undefined, group)
          : element("rect", { x: px - 2.5, y: py - 2.5, width: 5, height: 5 }, undefined, group);
      element("title", {}, `${data.labels[index]} · ${series.name}: ${value}`, mark);
    });
  });
  figure.append(svg);
  const legend = document.createElement("ul");
  legend.className = "chart-legend";
  legend.setAttribute("aria-label", "Chart series");
  data.series.forEach((series, index) => {
    const item = document.createElement("li");
    item.className = `chart-series-${index}`;
    // Position identifies grouped bars; shape and line style identify lines.
    item.textContent = `${data.kind === "bar" ? index === 0 ? "Left" : "Right" : index === 0 ? "● Solid" : "■ Dashed"}: ${series.name}`;
    if (data.series.length === 1) item.textContent = series.name;
    legend.append(item);
  });
  figure.append(legend);
  const details = document.createElement("details");
  const summary = document.createElement("summary"); summary.textContent = "Data table";
  const table = document.createElement("table");
  const tableCaption = document.createElement("caption"); tableCaption.textContent = `${data.title} — ${data.yLabel}`;
  table.append(tableCaption);
  const head = document.createElement("thead");
  const heading = document.createElement("tr");
  for (const name of [data.xLabel, ...data.series.map(series => series.name)]) {
    const cell = document.createElement("th"); cell.scope = "col"; cell.textContent = name; heading.append(cell);
  }
  head.append(heading); table.append(head);
  const body = document.createElement("tbody");
  data.labels.forEach((name, index) => {
    const row = document.createElement("tr");
    const label = document.createElement("th"); label.scope = "row"; label.textContent = name; row.append(label);
    for (const series of data.series) {
      const cell = document.createElement("td"); cell.textContent = String(series.values[index]); row.append(cell);
    }
    body.append(row);
  });
  table.append(body); details.append(summary, table); figure.append(details);
  return figure;
}
