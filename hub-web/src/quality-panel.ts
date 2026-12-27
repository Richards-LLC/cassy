import "./quality-panel.css";
import { html, setHtml, type SafeHtml } from "./html";
import { dismissModal, openModal } from "./modal";
import { ACTORS, qualityView, tokens, type Point, type QualityReport, type QualityView, type ReleaseRecords, type RubricRow, type WakeSourceRow } from "./quality-model";

export interface QualityHost {
  load(signal: AbortSignal): Promise<QualityReport>;
}

const fmt = (row: RubricRow, value: number | undefined) => value === undefined || !row.format ? "–" : row.format(value);

function chart(row: RubricRow & { points: Point[] }, hero: boolean): SafeHtml {
  const points = row.points.map((point, index) => ({ ...point, index })).filter((point): point is Point & { index: number; value: number } => point.value !== undefined);
  if (points.length < 2) return html``;
  const [width, height] = hero ? [560, 200] : [120, 28];
  const [left, right, top, bottom] = hero ? [24, 56, 22, 34] : [2, 2, 4, 4];
  const w = width - left - right, h = height - top - bottom, count = row.points.length;
  const peak = Math.max(...points.map(point => point.value)) * 1.15 || 1;
  const x = (index: number) => left + (count > 1 ? index * w / (count - 1) : 0);
  const y = (value: number) => top + h - value / peak * h;
  const parts = [html`<line x1="${left}" y1="${top + h}" x2="${left + w}" y2="${top + h}" class="quality-axis"/>`];
  row.points.forEach((point, index) => {
    if (!point.change) return;
    parts.push(html`<line x1="${x(index).toFixed(1)}" y1="${top}" x2="${x(index).toFixed(1)}" y2="${top + h}" class="quality-marker"/>`);
    if (hero) parts.push(html`<path d="M${(x(index) - 4).toFixed(1)},${top + h + 4} l4,6 l4,-6 z" class="quality-marker-head"><title>${point.label} changed: ${point.change}</title></path>`);
  });
  const path = (list: typeof points) => list.map((point, i) => `${i ? "L" : "M"}${x(point.index).toFixed(1)},${y(point.value).toFixed(1)}`).join(" ");
  parts.push(html`<path d="${path(points.slice(0, -1))}" class="quality-series"/>`, html`<path d="${path(points.slice(-2))}" class="quality-lead"/>`);
  for (const point of points) {
    const lead = point === points.at(-1);
    parts.push(html`<circle cx="${x(point.index).toFixed(1)}" cy="${y(point.value).toFixed(1)}" r="${hero ? (lead ? 5 : 2.5) : (lead ? 3 : 1.6)}" class="${lead ? "quality-dot-lead" : "quality-dot"}"/>`);
    if (!hero) continue;
    const below = y(point.value) - top < 18 && !lead;
    parts.push(html`<text x="${(x(point.index) + (lead ? 8 : 0)).toFixed(1)}" y="${(below ? y(point.value) + 16 : y(point.value) - 8).toFixed(1)}" class="${lead ? "quality-value-lead" : "quality-value"}" text-anchor="${lead ? "start" : "middle"}">${fmt(row, point.value)}</text>`);
  }
  if (hero) row.points.forEach((point, index) => parts.push(html`<text x="${x(index).toFixed(1)}" y="${top + h + 26}" class="quality-tick" text-anchor="middle">${point.label}</text>`));
  return html`<svg viewBox="0 0 ${width} ${height}" role="img" aria-label="${row.name} by release, ${row.points[0].label} to ${row.points.at(-1)!.label}" preserveAspectRatio="none" class="quality-chart${hero ? "" : " quality-spark"}">${parts}</svg>`;
}

const releaseButton = (point: Point) => html`<button type="button" class="quality-release" data-quality-release="${point.release}" aria-label="Records behind ${point.label}">${point.label}</button>`;
const eastern = (iso: string) => `${new Date(iso).toLocaleString("en-US", { timeZone: "America/New_York", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })} ET`;
const reference = (link: string | null | undefined, text: string) => link && /^https:\/\//.test(link) ? html`<a href="${link}" target="_blank" rel="noopener noreferrer">${text}</a>` : html`${text}`;

const wakeTable = (rows: readonly WakeSourceRow[], label: string) => rows.length ? html`<table class="quality-data quality-wakes"><caption class="quality-eyebrow">Supervisor tokens by wake source, ${label}</caption><thead><tr><th scope="col">Supervisor</th><th scope="col">Woken by</th><th scope="col">Wakes</th><th scope="col">No-op</th><th scope="col">Avg input</th><th scope="col">Was</th><th scope="col">Total</th></tr></thead><tbody>${rows.map(row => html`<tr><th scope="row">${row.supervisor}</th><td>${row.source}</td><td>${row.wakes}</td><td>${row.noOp}</td><td>${tokens(row.average)}</td><td>${row.was === undefined ? "–" : tokens(row.was)}</td><td>${tokens(row.total)}</td></tr>`)}</tbody></table>` : html``;

export function recordsMarkup(records: ReleaseRecords): SafeHtml {
  const merged = records.coverage !== undefined
    ? html`<p class="quality-quiet">Per-delivery rates are unknown for ${records.label}: ${records.coverage}.</p>`
    : records.merged.length ? html`<ul class="quality-list">${records.merged.map(row => html`<li data-task="${row.task}"><span>${row.title || row.task}</span><code>${row.task}</code><time datetime="${row.merged_at}">${eastern(row.merged_at)}</time></li>`)}</ul>` : html`<p class="quality-quiet">No deliveries merged.</p>`;
  const friction = records.friction.length ? html`<ul class="quality-list">${records.friction.map(row => html`<li data-reference="${row.reference}"><span>${row.title || row.reference}</span><code>${reference(row.link, row.reference)}</code><span class="quality-state">${row.status ?? row.state}</span></li>`)}</ul>` : html`<p class="quality-quiet">No friction filed.</p>`;
  return html`<h3 id="quality-records-title" tabindex="-1">Behind ${records.label}</h3><div class="quality-split"><section><p class="quality-eyebrow">Merged deliveries${records.deliveries === undefined ? "" : ` · ${records.deliveries}`}</p>${merged}</section><section><p class="quality-eyebrow">Friction filed · ${records.friction.length}</p>${friction}</section></div>${wakeTable(records.wakeSources, records.label)}`;
}

function dataTable(row: RubricRow & { points: Point[] }): SafeHtml {
  const perHour = row.points.some(point => point.perHour !== undefined);
  const head = html`<tr><th scope="col">Release</th><th scope="col">${row.unit}</th>${perHour ? html`<th scope="col">Per hour</th>` : ""}<th scope="col">Window</th></tr>`;
  const body = row.points.map(point => html`<tr><th scope="row">${releaseButton(point)}</th><td>${fmt(row, point.value)}</td>${perHour ? html`<td>${fmt(row, point.perHour)}</td>` : ""}<td>${point.hours.toFixed(1)} h</td></tr>`);
  const changes = row.points.filter(point => point.change).map(point => `${point.label}: ${point.change}`);
  return html`<table class="quality-data"><thead>${head}</thead><tbody>${body}</tbody></table>${changes.length ? html`<p>▾ changed a gate or skill. ${changes.join("; ")}.</p>` : ""}`;
}

function rubricRow(row: RubricRow): SafeHtml {
  if (!row.points) return html`<li class="quality-rubric quality-pending" data-testid="quality-pending"><span class="quality-now">–</span><span class="quality-name">${row.name}<small>${row.unit}</small></span><span class="quality-source">awaiting ${row.pending ?? "scoring"}</span></li>`;
  const points = row.points, word = row.trend?.word ?? "no change";
  return html`<li class="quality-rubric" data-testid="quality-rubric" data-trend="${word}"><span class="quality-now">${fmt(row, points.at(-1)?.value)}</span><span class="quality-name">${row.name}<small>${row.unit}</small></span><span class="quality-spark-cell">${chart({ ...row, points }, false)}</span><span class="quality-was">was ${fmt(row, points.at(-2)?.value)}</span><span class="quality-change">${row.trend?.change ?? "no data"}</span><details class="quality-row-data"><summary>Data</summary>${dataTable({ ...row, points })}</details></li>`;
}

export function qualityMarkup(view: QualityView): SafeHtml {
  const hero = view.hero;
  const heroMarkup = hero ? html`<section class="quality-hero" aria-labelledby="quality-verdict"><div><p class="quality-eyebrow">Moved most this release · ${hero.actor}</p><h3 id="quality-verdict" class="quality-verdict">${hero.name} <em class="quality-factor">${hero.trend.change}</em> in ${view.current}</h3><p class="quality-why"><strong>${fmt(hero, hero.points.at(-1)?.value)}</strong> against <strong>${fmt(hero, hero.points.at(-2)?.value)}</strong> ${hero.unit}.</p></div><figure class="quality-figure"><figcaption class="quality-eyebrow">${hero.name}, ${hero.unit}, by release</figcaption>${chart(hero, true)}<details><summary>Data and change markers</summary>${dataTable(hero)}</details></figure></section>` : "";
  const groups = ACTORS.map(([actor, title]) => {
    const rows = view.rubrics.filter(row => row.actor === actor);
    return html`<section class="quality-group"><h4>${title} <span>${rows.filter(row => row.points).length} of ${rows.length} measured</span></h4><ul class="quality-rubrics">${rows.map(rubricRow)}</ul></section>`;
  });
  const wake = wakeTable(view.wakeSources, view.current);
  const mix = view.interventions.length ? html`<ul class="quality-mix">${view.interventions.map(([kind, count]) => html`<li><b>${count}</b><span>${kind.replace(/_/g, " ")}</span></li>`)}</ul>` : html`<p class="quality-quiet">No gate overrides.</p>`;
  const serious = view.serious.length ? html`<table class="quality-drill"><caption class="quality-eyebrow">Serious friction filed this release</caption><thead class="sr-only"><tr><th scope="col">Severity</th><th scope="col">Title</th><th scope="col">State</th><th scope="col">Reference</th></tr></thead><tbody>${view.serious.map(row => html`<tr><td class="quality-sev" data-severity="${row.severity ?? ""}">${(row.severity ?? "").toUpperCase()}</td><td>${(row.title ?? "").split(" (GH")[0]}</td><td class="quality-state">${row.state}</td><td class="quality-ref">${reference(row.link, row.reference)}</td></tr>`)}</tbody></table>` : html`<p class="quality-quiet">No P0 or P1 friction filed this release.</p>`;
  return html`${heroMarkup}<section class="quality-card" aria-labelledby="quality-rubrics-title"><h3 id="quality-rubrics-title">Every rubric, by who it scores</h3><div class="quality-groups">${groups}</div></section><section class="quality-card" aria-labelledby="quality-behind-title"><h3 id="quality-behind-title">Behind the numbers</h3><div class="quality-split"><div><p class="quality-eyebrow">Gate overrides, by kind</p>${mix}</div>${serious}</div>${wake}<p class="quality-folio">Source: the friction ledger, ${view.rubrics.find(row => row.points)?.points?.[0]?.label ?? view.current} to ${view.current}${view.inProgress ? " in progress" : ""}. Rates are per merged delivery from the merge record; each row's data shows per hour, and a release there opens its records.</p></section><section class="quality-card quality-records" aria-labelledby="quality-records-title" hidden></section>`;
}

export class QualitySheet {
  private dialog?: HTMLDialogElement;
  private loads = new AbortController();
  private view?: QualityView;
  constructor(private readonly host: QualityHost, private readonly doc: Document = document) {}

  open(project: string): void {
    const dialog = this.ensureDialog();
    this.loads.abort(); this.loads = new AbortController();
    const signal = this.loads.signal;
    dialog.querySelector(".quality-project")!.textContent = project;
    const body = dialog.querySelector<HTMLElement>(".quality-body")!;
    setHtml(body, html`<p>Reading the friction ledger…</p>`);
    openModal(dialog, { fallbackOpener: "#command-palette-toggle" });
    void this.host.load(signal).then(report => {
      if (signal.aborted) return;
      const view = this.view = qualityView(report);
      dialog.querySelector(".quality-window")!.textContent = view ? `${view.current}${view.inProgress ? " in progress" : ""} · ${view.hours.toFixed(0)} h${view.inProgress ? " so far" : ""}${view.previous ? ` · vs ${view.previous}` : ""}` : "";
      setHtml(body, view ? qualityMarkup(view) : html`<p class="quality-quiet">No releases in this project's friction ledger yet.</p>`);
    }, () => {
      if (signal.aborted) return;
      setHtml(body, html`<p role="alert">Could not read this project's friction ledger. The machine may be offline or on an older Cassy. <button type="button" data-quality-retry>Try again</button></p>`);
    });
  }

  private ensureDialog(): HTMLDialogElement {
    if (this.dialog?.isConnected) return this.dialog;
    const dialog = this.doc.createElement("dialog");
    dialog.className = "quality-sheet"; dialog.setAttribute("aria-labelledby", "quality-title");
    setHtml(dialog, html`<header class="quality-heading"><div class="quality-lockup"><h2 id="quality-title">Quality</h2> <span class="quality-project"></span> <span class="quality-window"></span></div><button type="button" data-quality-close aria-label="Close quality" autofocus>Close</button></header><div class="quality-body"></div>`);
    this.doc.body.append(dialog); this.dialog = dialog;
    dialog.addEventListener("close", () => this.loads.abort());
    dialog.addEventListener("click", event => {
      const button = (event.target as Element).closest<HTMLButtonElement>("button");
      if (button?.hasAttribute("data-quality-close")) dismissModal(dialog);
      if (button?.hasAttribute("data-quality-retry")) this.open(dialog.querySelector(".quality-project")!.textContent ?? "");
      const records = button?.dataset.qualityRelease !== undefined ? this.view?.records[Number(button.dataset.qualityRelease)] : undefined;
      const region = dialog.querySelector<HTMLElement>(".quality-records");
      if (records && region) {
        setHtml(region, recordsMarkup(records)); region.hidden = false;
        region.querySelector<HTMLElement>("#quality-records-title")!.focus();
      }
    });
    return dialog;
  }
}
