import { escapeHtml } from "./cloud-brand";
import type { ProjectCrown } from "./types";

const CROWN_SILENT_MS = 4 * 60_000;
const CROWN_URGENT_MS = 2 * 60_000;

const CROWN_PATHS = '<path fill="currentColor" stroke="currentColor" stroke-linejoin="round" d="M.5 3.5L4 7l3-5.5L10 7l3.5-3.5-1 7h-11z"></path><path fill="currentColor" d="M1 12h12v2H1z"></path>';

export function crownMarkup(): string {
  return `<svg class="project-crown" data-testid="project-crown" viewBox="0 0 14 14" role="img" aria-label="Crown holder" focusable="false">${CROWN_PATHS}</svg>`;
}

export function projectCrown(rows: readonly { crown?: ProjectCrown }[]): ProjectCrown | undefined {
  let newest: ProjectCrown | undefined;
  for (const { crown } of rows) {
    if (crown && (!newest || Date.parse(crown.renewed_at) > Date.parse(newest.renewed_at))) newest = crown;
  }
  return newest;
}

export function holdsCrown(own: ProjectCrown | undefined, crown: ProjectCrown | undefined): boolean {
  return Boolean(own?.held_by_session && crown && own.holder === crown.holder && own.machine === crown.machine);
}

type CrownCountdown = { state: "quiet" } | { state: "counting" | "urgent"; text: string };

export function crownCountdown(crown: Pick<ProjectCrown, "renewed_at" | "passes_at">, now: number = Date.now()): CrownCountdown {
  const renewed = Date.parse(crown.renewed_at);
  const passes = Date.parse(crown.passes_at);
  if (!Number.isFinite(renewed) || !Number.isFinite(passes) || now - renewed <= CROWN_SILENT_MS) return { state: "quiet" };
  const left = passes - now;
  return { state: left < CROWN_URGENT_MS ? "urgent" : "counting", text: left <= 0 ? "passes now" : `passes in ${Math.ceil(left / 60_000)} min` };
}

export function crownCountdownMarkup(crown: ProjectCrown, now: number = Date.now()): string {
  const countdown = crownCountdown(crown, now);
  return `<span class="crown-countdown" data-testid="crown-countdown" data-crown-renewed="${escapeHtml(crown.renewed_at)}" data-crown-passes="${escapeHtml(crown.passes_at)}" data-crown-state="${countdown.state}">${countdown.state === "quiet" ? "" : countdown.text}</span>`;
}

export function updateCrownCountdowns(root: ParentNode, now: number = Date.now()): void {
  for (const node of root.querySelectorAll<HTMLElement>("[data-crown-passes]")) {
    const countdown = crownCountdown({ renewed_at: node.dataset.crownRenewed ?? "", passes_at: node.dataset.crownPasses ?? "" }, now);
    const text = countdown.state === "quiet" ? "" : countdown.text;
    if (node.dataset.crownState !== countdown.state) node.dataset.crownState = countdown.state;
    if (node.textContent !== text) node.textContent = text;
  }
}
