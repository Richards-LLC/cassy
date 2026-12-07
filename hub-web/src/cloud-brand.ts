import cassyMark from "../public/favicon.svg?raw";
import { escapeHtml } from "./html";

export { escapeHtml };

export function projectName(path: string | undefined): string {
  return projectTitle(path) || "Project unavailable";
}

/** The project's folder name, or undefined when the session names no project
 * (callers then title by the supervisor codename, not a status phrase). */
export function projectTitle(path: string | undefined): string | undefined {
  return path?.trim().split(/[\\/]+/).filter(Boolean).at(-1) || undefined;
}

const action = "var(--color-action)";
const onAction = "var(--color-on-action)";
const link = "var(--color-verdict)";
const ribbonTint = (weight: number) => `color-mix(in srgb, ${onAction} ${weight}%, ${action})`;
const themePaint: Record<string, string> = {
  "#7656FA": action,
  "#5B3FE0": action,
  "#3E5BEA": link,
  "#FFFFFF": onAction,
  "#E6ECFF": ribbonTint(95),
  "#A9C2FF": ribbonTint(85),
  "#B8F5EA": ribbonTint(90),
  "#6FE0D0": ribbonTint(78),
};
// Keep the install icon's geometry as the single source for the themed mark.
const themedMark = cassyMark.trim().replace(/<!--[^]*?-->/g, "")
  .replace(/(fill|stop-color)="(#[\da-f]{6})"/gi, (attribute, name, colour) => {
    const paint = themePaint[colour.toUpperCase()];
    return paint ? `${name}="${paint}"` : attribute;
  });
let markId = 0;

function cloudMark(): string {
  // Inline SVG inherits the palette. Each copy needs its own gradient IDs:
  // the hidden thread-header mark also lives in the same document.
  return themedMark.replace("<svg ", '<svg class="cloud-brand-mark" aria-hidden="true" focusable="false" ')
    .replace(/<title>[^<]*<\/title>/, "")
    .replace('width="512" height="512"', 'width="32" height="32"')
    .replaceAll(/(id="|url\(#)cassy-/g, `$1cassy-${++markId}-`);
}

/** A tab icon lives in its own document, so resolve its palette before encoding it. */
export function paintTabIcon(root: HTMLElement): void {
  const icon = root.querySelector<HTMLLinkElement>('link[rel="icon"][type="image/svg+xml"]');
  if (!icon) return;
  const style = getComputedStyle(root);
  const svg = themedMark.replaceAll(/var\((--[\w-]+)\)/g, (_, token) =>
    escapeHtml(style.getPropertyValue(token).trim()));
  const src = `data:image/svg+xml,${encodeURIComponent(svg)}`;
  if (icon.getAttribute("href") !== src) icon.href = src;
}

export function cloudBrand(): string {
  return `<span class="cloud-brand">${cloudMark()}<span>Cassy Cloud</span></span>`;
}

/**
 * The list header's lockup as the Cassy Cloud apps switch (cas-eaa3): the same
 * mark and wordmark, plus a chevron, opening the Commander ↔ Explorer popover
 * (#app-switcher). The lockup is the switch so the header gains no width or row.
 */
export function cloudBrandSwitcher(): string {
  return `<button id="app-switcher-toggle" class="cloud-brand cloud-brand-switch" type="button" popovertarget="app-switcher" aria-label="Cassy Cloud apps" aria-description="Switch between Commander and Explorer" title="Switch between Commander and Explorer">${cloudMark()}<span class="cloud-brand-word">Cassy Cloud</span><svg class="cloud-brand-chevron" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg></button>`;
}

export function projectBadge(path: string | undefined): string {
  return `<span class="project-badge">${escapeHtml(projectName(path))}</span>`;
}
