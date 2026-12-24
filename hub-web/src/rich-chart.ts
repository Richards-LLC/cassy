import "./rich-chart.css";

const KINDS = ["line", "bar", "area", "stacked", "scatter", "donut", "sparkline"] as const;
type Kind = typeof KINDS[number];
interface Series { name: string; values: number[]; points: Array<[number, number]> }
interface Chart {
  kind: Kind;
  title: string;
  xLabel: string;
  yLabel: string;
  labels: string[];
  series: Series[];
}
/** One hover or focus target: where the cursor sits and what the readout says. A rule is a full-height guide. */
interface Stop { x: number; y: number; text: string; rule?: [number, number] }
type Add = (parent: Element, tag: string, attrs: Record<string, string | number>, text?: string) => SVGElement;

const MAX_SOURCE = 65_536, MAX_POINTS = 256, MAX_SERIES = 8;
const NS = "http://www.w3.org/2000/svg";
/** Series identity never rests on colour: a mark shape and line style repeat it, and bars, stacks and slices are numbered in drawing order. */
const GLYPHS = ["●", "■", "▲", "◆", "○", "□", "△", "◇"];
const DASHES = ["none", "5 3", "2 2", "8 3 2 3", "1 3", "10 4", "5 2 1 2", "3 5"];
const ORDINALS = ["1st", "2nd", "3rd", "4th", "5th", "6th", "7th", "8th"];

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function label(value: unknown, limit: number): value is string {
  return typeof value === "string" && value.trim().length > 0 && value.length <= limit && !/[\u0000-\u001f\u007f]/.test(value);
}

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= 1e12;
}

/** A small JSON-only dialect: bounded before parsing and before drawing.
 * v1 (line and bar over shared labels) reads unchanged. v2 adds area, stacked, donut and sparkline over the same
 * shape, and scatter, whose series carry `points: [[x, y], …]` instead of `values` over `labels`.
 */
function parseChart(source: string): Chart {
  if (source.length > MAX_SOURCE || new TextEncoder().encode(source).length > MAX_SOURCE) throw new Error("Chart source exceeds 64 KiB");
  const data: unknown = JSON.parse(source);
  if (!record(data) || !KINDS.includes(data.kind as Kind) ||
      !label(data.title, 160) || !label(data.xLabel, 24) || !label(data.yLabel, 24) ||
      !Array.isArray(data.series) || data.series.length < 1 || data.series.length > (data.kind === "donut" ? 1 : MAX_SERIES)) throw new Error("Invalid chart");
  const kind = data.kind as Kind;
  const scatter = kind === "scatter", whole = kind === "stacked" || kind === "donut";
  const labels: unknown = scatter ? [] : data.labels;
  if (!Array.isArray(labels) || !scatter && (labels.length < 1 || labels.length > (kind === "donut" ? MAX_SERIES : MAX_POINTS)) ||
      !labels.every(item => label(item, 80)) || new Set(labels).size !== labels.length) throw new Error("Invalid chart labels");
  const names = new Set<string>();
  const series = data.series.map((item: unknown): Series => {
    if (!record(item) || !label(item.name, 80) || names.has(item.name)) throw new Error("Invalid chart series");
    names.add(item.name);
    const values: unknown = scatter ? item.points : item.values;
    if (!Array.isArray(values) || (scatter ? values.length < 1 || values.length > MAX_POINTS : values.length !== labels.length)) throw new Error("Invalid chart series");
    if (scatter) {
      if (!values.every(point => Array.isArray(point) && point.length === 2 && point.every(finite))) throw new Error("Invalid chart points");
      return { name: item.name, values: [], points: values as Array<[number, number]> };
    }
    // Parts of a whole cannot be negative, and a whole cannot be nothing.
    if (!values.every(finite) || whole && values.some(value => value < 0)) throw new Error("Invalid chart values");
    return { name: item.name, values, points: [] };
  });
  if (kind === "donut" && series[0]!.values.every(value => value === 0)) throw new Error("Invalid chart values");
  return { kind, title: data.title, xLabel: data.xLabel, yLabel: data.yLabel, labels: labels as string[], series };
}

const round = (value: number): number => Math.round(value * 100) / 100;
const short = (text: string, limit: number): string => text.length > limit ? `${text.slice(0, limit - 1)}…` : text;

function tick(value: number): string {
  if (value === 0) return "0";
  return Math.abs(value) >= 1e5 || Math.abs(value) < 0.01
    ? value.toExponential(1) : new Intl.NumberFormat("en", { maximumSignificantDigits: 3 }).format(value);
}

/** A readable axis over a set of values, from zero when asked: round bounds, and about five even steps of 1, 2, 2.5 or 5 times a power of ten. */
function axis(values: number[], zero: boolean): number[] {
  let low = Math.min(...values, ...(zero ? [0] : [])), high = Math.max(...values, ...(zero ? [0] : []));
  if (low === high) { low -= zero ? 0 : 1; high += 1; }
  const rough = (high - low) / 5, power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].find(multiple => multiple * power >= rough)! * power;
  const first = Math.floor(low / step);
  return Array.from({ length: Math.ceil(high / step) - first + 1 }, (_, index) => (first + index) * step);
}

/** One of four shapes, filled for the first four series and hollow for the rest. */
function mark(add: Add, parent: Element, series: number, x: number, y: number): void {
  const r = 2.5, hollow: Record<string, string> = series < 4 ? {} : { class: "chart-hollow" };
  if (series % 4 === 0) add(parent, "circle", { cx: x, cy: y, r, ...hollow });
  else if (series % 4 === 1) add(parent, "rect", { x: x - r, y: y - r, width: r * 2, height: r * 2, ...hollow });
  else if (series % 4 === 2) add(parent, "polygon", { points: `${round(x)},${round(y - r - 1)} ${round(x + r + 1)},${round(y + r)} ${round(x - r - 1)},${round(y + r)}`, ...hollow });
  else add(parent, "polygon", { points: `${round(x)},${round(y - r - 1)} ${round(x + r + 1)},${round(y)} ${round(x)},${round(y + r + 1)} ${round(x - r - 1)},${round(y)}`, ...hollow });
}

/** Line, area, grouped bar, stacked bar and scatter share one frame: a zero-based value axis and a category or number axis. */
function cartesian(data: Chart, add: Add, svg: Element, width: number, height: number): Stop[] {
  const { kind, labels, series } = data;
  const scatter = kind === "scatter", stacked = kind === "stacked";
  const left = 56, right = width - 12, top = 28, bottom = height - 44;
  const sums = labels.map((_, index) => series.reduce((sum, item) => sum + item.values[index]!, 0));
  const yTicks = axis(scatter ? series.flatMap(item => item.points.map(point => point[1])) : stacked ? sums : series.flatMap(item => item.values), !scatter);
  const xTicks = scatter ? axis(series.flatMap(item => item.points.map(point => point[0])), false) : [0, 1];
  const low = yTicks[0]!, high = yTicks.at(-1)!, xLow = xTicks[0]!, xHigh = xTicks.at(-1)!;
  const y = (value: number): number => bottom - (value - low) / (high - low) * (bottom - top);
  const step = (right - left) / Math.max(1, labels.length);
  const x = (index: number): number => left + step * (index + 0.5);
  const px = (value: number): number => left + (value - xLow) / (xHigh - xLow) * (right - left);

  for (const value of yTicks) {
    add(svg, "line", { x1: left, x2: right, y1: y(value), y2: y(value), class: "chart-grid" });
    add(svg, "text", { x: left - 6, y: y(value) + 4, "text-anchor": "end", class: "chart-figure" }, tick(value));
  }
  const base = scatter ? bottom : y(0);
  add(svg, "line", { x1: left, x2: right, y1: base, y2: base, class: "chart-axis" });
  add(svg, "text", { x: left, y: 14 }, data.yLabel);
  add(svg, "text", { x: (left + right) / 2, y: height - 8, "text-anchor": "middle" }, data.xLabel);
  if (scatter) {
    // Every other step when the plot is too narrow for all of them.
    const every = Math.ceil(xTicks.length * 48 / (right - left));
    xTicks.forEach((value, index) => { if (index % every === 0) add(svg, "text", { x: px(value), y: bottom + 18, "text-anchor": "middle", class: "chart-figure" }, tick(value)); });
  } else {
    // As many category names as fit, at an even stride; the data table keeps every one.
    const slot = Math.min(10, Math.max(...labels.map(name => name.length))) * 6.5 + 12;
    const every = Math.ceil(labels.length * slot / (right - left));
    labels.forEach((name, index) => { if (index % every === 0) add(add(svg, "text", { x: x(index), y: bottom + 18, "text-anchor": "middle" }, short(name, 10)), "title", {}, name); });
  }

  const floor = labels.map(() => 0);
  series.forEach((item, seriesIndex) => {
    const group = add(svg, "g", { class: `chart-series chart-series-${seriesIndex}` });
    add(group, "title", {}, item.name);
    if (scatter) { for (const [pointX, pointY] of item.points) mark(add, group, seriesIndex, px(pointX), y(pointY)); return; }
    const points = item.values.map((value, index) => `${round(x(index))},${round(y(value))}`).join(" ");
    if (kind === "area") add(group, "polygon", { points: `${round(x(0))},${round(base)} ${points} ${round(x(labels.length - 1))},${round(base)}`, class: "chart-area" });
    if (kind === "line" || kind === "area") add(group, "polyline", { points, class: "chart-line", "stroke-dasharray": DASHES[seriesIndex]! });
    item.values.forEach((value, index) => {
      if (kind === "bar") {
        const bar = step * 0.8 / series.length;
        add(group, "rect", { x: left + step * (index + 0.1) + seriesIndex * bar, y: Math.min(y(value), base), width: bar, height: Math.abs(base - y(value)), class: "chart-bar" });
      } else if (stacked) {
        add(group, "rect", { x: left + step * (index + 0.15), y: y(floor[index]! + value), width: step * 0.7, height: y(floor[index]!) - y(floor[index]! + value), class: "chart-bar" });
        floor[index] = floor[index]! + value;
      } else if (labels.length <= 24) mark(add, group, seriesIndex, x(index), y(value));
    });
  });
  if (scatter) return series.flatMap(item => item.points.map(([pointX, pointY]) => ({ x: px(pointX), y: y(pointY), text: `${item.name} · ${data.xLabel} ${pointX} · ${data.yLabel} ${pointY}` })));
  return labels.map((name, index) => ({ x: x(index), y: top, rule: [top, bottom], text: [name, ...series.map(item => `${item.name} ${item.values[index]}`)].join(" · ") }));
}

/** Parts of one whole, clockwise from the top, each a dashed stroke of one ring so a single full slice needs no special arc. */
function donut(data: Chart, add: Add, svg: Element, width: number, height: number): Stop[] {
  const values = data.series[0]!.values;
  const total = values.reduce((sum, value) => sum + value, 0);
  const cx = width / 2, cy = height / 2, ring = Math.min(width, height) / 2 * 0.34, r = Math.min(width, height) / 2 - 8 - ring / 2;
  const around = 2 * Math.PI * r;
  let start = 0;
  const stops = values.map((value, index): Stop => {
    const share = value / total, middle = (start + share / 2) * 2 * Math.PI;
    const group = add(svg, "g", { class: `chart-series chart-series-${index}` });
    add(group, "title", {}, data.labels[index]!);
    add(group, "circle", { cx, cy, r, class: "chart-slice", "stroke-width": ring, "stroke-dasharray": `${round(Math.max(0, share * around - 1))} ${round(around)}`, "stroke-dashoffset": -start * around, transform: `rotate(-90 ${round(cx)} ${round(cy)})`, "data-stop": index });
    start += share;
    return { x: cx + r * Math.sin(middle), y: cy - r * Math.cos(middle), text: `${data.labels[index]} · ${value} · ${round(share * 100)}%` };
  });
  // Each slice wide enough to hold it carries its number from the key, so no slice is told apart by colour alone.
  stops.forEach((stop, index) => { if (values[index]! / total >= 0.04) add(svg, "text", { x: stop.x, y: stop.y + 4, "text-anchor": "middle", class: "chart-figure chart-number" }, String(index + 1)); });
  add(svg, "text", { x: cx, y: cy + 2, "text-anchor": "middle", class: "chart-figure chart-total" }, tick(total));
  add(svg, "text", { x: cx, y: cy + 18, "text-anchor": "middle" }, short(data.yLabel, 14));
  return stops;
}

/** One row per series, each on its own scale: a sparkline shows shape, and the last value states the level. */
function sparkline(data: Chart, add: Add, svg: Element, width: number, row: number): Stop[] {
  const { labels, series } = data;
  const name = Math.min(120, width * 0.3), left = name + 8, right = width - 76;
  const x = (index: number): number => labels.length === 1 ? (left + right) / 2 : left + (right - left) * index / (labels.length - 1);
  series.forEach((item, seriesIndex) => {
    const top = seriesIndex * row + 6, bottom = (seriesIndex + 1) * row - 6;
    const low = Math.min(...item.values), high = Math.max(...item.values);
    const y = (value: number): number => high > low ? bottom - (value - low) / (high - low) * (bottom - top) : (top + bottom) / 2;
    const group = add(svg, "g", { class: `chart-series chart-series-${seriesIndex}` });
    add(add(group, "text", { x: 0, y: (top + bottom) / 2 + 4, class: "chart-name" }, short(item.name, Math.max(4, Math.floor(name / 7)))), "title", {}, item.name);
    add(group, "polyline", { points: item.values.map((value, index) => `${round(x(index))},${round(y(value))}`).join(" "), class: "chart-line" });
    mark(add, group, 0, x(labels.length - 1), y(item.values.at(-1)!));
    add(group, "text", { x: width, y: (top + bottom) / 2 + 4, "text-anchor": "end", class: "chart-figure chart-name" }, tick(item.values.at(-1)!));
  });
  const end = series.length * row;
  return labels.map((text, index) => ({ x: x(index), y: 0, rule: [0, end], text: [text, ...series.map(item => `${item.name} ${item.values[index]}`)].join(" · ") }));
}

/** The exact values, always one disclosure away: a row per category, or per point for a scatter. */
function dataTable(document: Document, data: Chart): HTMLElement {
  const scatter = data.kind === "scatter";
  const details = document.createElement("details");
  const summary = document.createElement("summary"); summary.textContent = "Data table";
  const scroll = document.createElement("div"); scroll.className = "chart-table";
  const table = document.createElement("table");
  const tableCaption = document.createElement("caption"); tableCaption.textContent = `${data.title} — ${data.yLabel}`;
  table.append(tableCaption);
  const head = document.createElement("thead");
  const heading = document.createElement("tr");
  const columns = scatter ? ["Series", data.xLabel, data.yLabel] : [data.xLabel, ...data.series.map(series => series.name)];
  if (columns.length > 4) table.dataset.wide = "";
  for (const name of columns) {
    const cell = document.createElement("th"); cell.scope = "col"; cell.textContent = name; heading.append(cell);
  }
  head.append(heading); table.append(head);
  const body = document.createElement("tbody");
  const rows = scatter
    ? data.series.flatMap(series => series.points.map(point => [series.name, ...point]))
    : data.labels.map((name, index) => [name, ...data.series.map(series => series.values[index]!)]);
  for (const [name, ...values] of rows) {
    const row = document.createElement("tr");
    const label = document.createElement("th"); label.scope = "row"; label.textContent = String(name); row.append(label);
    for (const value of values) {
      const cell = document.createElement("td"); cell.textContent = String(value); row.append(cell);
    }
    body.append(row);
  }
  table.append(body); scroll.append(table); details.append(summary, scroll);
  return details;
}

/** All source strings enter text nodes; there is no SVG/HTML source injection.
 * The figure is self-contained (`data-stage-kind="chart"`) and redraws to the width it is given, so a stage mounts
 * the same call full-bleed.
 */
export function chart(document: Document, source: string): HTMLElement {
  const data = parseChart(source);
  const { kind, series } = data;
  const figure = document.createElement("figure");
  figure.className = "rich-chart";
  figure.dataset.stageKind = "chart";
  const caption = document.createElement("figcaption");
  caption.textContent = data.title;
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("role", "img");
  svg.setAttribute("tabindex", "0");
  svg.setAttribute("aria-label", `${data.title}. ${kind === "stacked" ? "Stacked bar" : kind[0]!.toUpperCase() + kind.slice(1)} chart. ${data.xLabel}; ${data.yLabel}. Exact values in the data table.`);
  const readout = document.createElement("output");
  readout.className = "chart-readout";
  figure.append(caption, svg, readout);
  const add: Add = (parent, tag, attrs, text) => {
    const node = document.createElementNS(NS, tag);
    for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, String(typeof value === "number" ? round(value) : value));
    if (text !== undefined) node.textContent = text;
    parent.append(node);
    return node;
  };

  let stops: Stop[] = [], active = -1, width = 0;
  const show = (index: number): void => {
    active = index;
    svg.querySelector(".chart-cursor")?.remove();
    const stop = stops[index];
    readout.textContent = stop?.text ?? "";
    if (stop?.rule) add(svg, "line", { x1: stop.x, x2: stop.x, y1: stop.rule[0], y2: stop.rule[1], class: "chart-cursor" });
    else if (stop) add(svg, "circle", { cx: stop.x, cy: stop.y, r: 7, class: "chart-cursor" });
  };
  /** Drawn in CSS pixels at the width on offer, so type stays its size and the plot takes the room. */
  const draw = (offered: number): void => {
    const next = Math.max(240, Math.round(offered));
    if (next === width) return;
    width = next;
    const row = 36;
    const height = kind === "sparkline" ? series.length * row : Math.round(Math.min(kind === "donut" ? 300 : 420, Math.max(200, width * 0.5)));
    svg.replaceChildren();
    svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
    add(svg, "title", {}, data.title);
    add(svg, "desc", {}, `${data.yLabel} by ${data.xLabel}. Series: ${series.map(item => item.name).join(", ")}. Open Data table for every value.`);
    stops = kind === "donut" ? donut(data, add, svg, width, height) : kind === "sparkline" ? sparkline(data, add, svg, width, row) : cartesian(data, add, svg, width, height);
    show(active);
  };
  draw(640);
  // A hidden figure reports no width; it keeps its last drawing until it is shown again.
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(entries => { const offered = entries[0]?.contentRect.width; if (offered) draw(offered); }).observe(figure);

  /** The stop under the pointer: the slice it is on, else the nearest category (by x) or point. */
  const at = (event: MouseEvent): number => {
    const hit = event.target instanceof Element ? event.target.closest("[data-stop]") : null;
    if (hit) return Number(hit.getAttribute("data-stop"));
    const rect = svg.getBoundingClientRect();
    const unit = rect.width > 0 ? width / rect.width : 1;
    const x = (event.clientX - rect.left) * unit, y = (event.clientY - rect.top) * unit;
    let nearest = -1, distance = Infinity;
    stops.forEach((stop, index) => {
      const away = stop.rule ? Math.abs(stop.x - x) : Math.hypot(stop.x - x, stop.y - y);
      if (away < distance) { distance = away; nearest = index; }
    });
    return nearest;
  };
  for (const type of ["pointermove", "pointerdown"]) svg.addEventListener(type, event => show(at(event as PointerEvent)));
  // A finger leaves as it lifts; its reading stays until the chart loses focus.
  svg.addEventListener("pointerleave", event => { if (event.pointerType === "mouse") show(-1); });
  svg.addEventListener("focus", () => { if (active < 0) show(0); });
  svg.addEventListener("blur", () => show(-1));
  svg.addEventListener("keydown", event => {
    const next = event.key === "ArrowRight" ? active + 1 : event.key === "ArrowLeft" ? active - 1 : event.key === "Home" ? 0 : event.key === "End" ? stops.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    show(Math.min(stops.length - 1, Math.max(0, next)));
  });

  // A sparkline names each row itself; every other kind needs a key.
  if (kind !== "sparkline") {
    const legend = document.createElement("ul");
    legend.className = "chart-legend";
    legend.setAttribute("aria-label", "Chart series");
    const drawn = kind === "bar" || kind === "stacked" || kind === "donut";
    const names = kind === "donut" ? data.labels : series.map(item => item.name);
    names.forEach((name, index) => {
      const item = document.createElement("li");
      const key = document.createElement("span");
      key.className = `chart-key chart-series-${index}`;
      key.textContent = drawn ? "■" : GLYPHS[index]!;
      // Position identifies bars, stacks and slices; shape and line style identify lines.
      const cue = names.length === 1 ? "" : !drawn ? kind === "line" && names.length === 2 ? index === 0 ? "Solid: " : "Dashed: " : ""
        : kind === "bar" && names.length === 2 ? index === 0 ? "Left: " : "Right: " : `${ORDINALS[index]}: `;
      item.append(key, ` ${cue}${name}`);
      legend.append(item);
    });
    figure.append(legend);
  }
  figure.append(dataTable(document, data));
  return figure;
}
